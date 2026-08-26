use std::f64::consts::PI;

use dvd_p4_mpeg2::{InverseQuantizedIntraBlock, inverse_dct};

const WIDTH: usize = 8;

fn block(coefficients: [i16; 64]) -> InverseQuantizedIntraBlock {
    InverseQuantizedIntraBlock { coefficients }
}

fn reference_basis() -> [[f64; WIDTH]; WIDTH] {
    std::array::from_fn(|x| {
        std::array::from_fn(|u| {
            let normalization = if u == 0 { 1.0 / 2.0_f64.sqrt() } else { 1.0 };
            let phase_index = u32::try_from((2 * x + 1) * u).expect("basis index is small");
            normalization * (f64::from(phase_index) * PI / 16.0).cos()
        })
    })
}

fn reference_idct(coefficients: &[i16; 64], basis: &[[f64; WIDTH]; WIDTH]) -> [i16; 64] {
    std::array::from_fn(|index| {
        let y = index / WIDTH;
        let x = index % WIDTH;
        let mut sum = 0.0;
        for (v, source_row) in coefficients.as_chunks::<WIDTH>().0.iter().enumerate() {
            for (u, &coefficient) in source_row.iter().enumerate() {
                sum += f64::from(coefficient) * basis[x][u] * basis[y][v];
            }
        }
        saturate_reference((sum / 4.0).round())
    })
}

#[allow(clippy::cast_possible_truncation)]
fn saturate_reference(rounded: f64) -> i16 {
    if rounded < -256.0 {
        -256
    } else if rounded > 255.0 {
        255
    } else {
        // `rounded` is integral and bounded to the exact i16 interval above.
        rounded as i16
    }
}

fn assert_peak_error_at_most_one(actual: &[i16; 64], expected: &[i16; 64]) {
    for (index, (&actual, &expected)) in actual.iter().zip(expected.iter()).enumerate() {
        assert!(
            actual.abs_diff(expected) <= 1,
            "sample {index}: actual {actual}, reference {expected}"
        );
    }
}

#[test]
fn reconstructs_zero_dc_rounding_and_saturation_boundaries() {
    assert_eq!(inverse_dct(&block([0; 64])).samples, [0; 64]);

    for (dc, expected) in [
        (4_i16, 1_i16),
        (-4, -1),
        (1024, 128),
        (2047, 255),
        (-2048, -256),
    ] {
        let mut coefficients = [0_i16; 64];
        coefficients[0] = dc;
        assert_eq!(inverse_dct(&block(coefficients)).samples, [expected; 64]);
    }
}

#[test]
fn matches_independent_horizontal_ac_fixture_and_signed_symmetry() {
    // Independently calculated from the Annex A real-number formula for
    // F[0][1] = 100, followed by its specified rounding and saturation.
    let mut coefficients = [0_i16; 64];
    coefficients[1] = 100;
    let expected = [
        17, 15, 10, 3, -3, -10, -15, -17, 17, 15, 10, 3, -3, -10, -15, -17, 17, 15, 10, 3, -3, -10,
        -15, -17, 17, 15, 10, 3, -3, -10, -15, -17, 17, 15, 10, 3, -3, -10, -15, -17, 17, 15, 10,
        3, -3, -10, -15, -17, 17, 15, 10, 3, -3, -10, -15, -17, 17, 15, 10, 3, -3, -10, -15, -17,
    ];
    let positive = inverse_dct(&block(coefficients));
    assert_eq!(positive.samples, expected);

    coefficients[1] = -100;
    let negative = inverse_dct(&block(coefficients));
    for (&positive, &negative) in positive.samples.iter().zip(negative.samples.iter()) {
        assert_eq!(negative, -positive);
    }
}

#[test]
fn matches_independent_two_dimensional_high_frequency_fixture() {
    // Independently calculated from Annex A for F[7][7] = 100.
    let mut coefficients = [0_i16; 64];
    coefficients[63] = 100;
    let expected = [
        1, -3, 4, -5, 5, -4, 3, -1, -3, 8, -12, 14, -14, 12, -8, 3, 4, -12, 17, -20, 20, -17, 12,
        -4, -5, 14, -20, 24, -24, 20, -14, 5, 5, -14, 20, -24, 24, -20, 14, -5, -4, 12, -17, 20,
        -20, 17, -12, 4, 3, -8, 12, -14, 14, -12, 8, -3, -1, 3, -4, 5, -5, 4, -3, 1,
    ];

    assert_eq!(inverse_dct(&block(coefficients)).samples, expected);
}

#[test]
fn meets_annex_a_peak_error_for_all_4096_dc_mismatch_blocks() {
    let basis = reference_basis();
    for dc in -2048_i16..=2047 {
        let mut coefficients = [0_i16; 64];
        coefficients[0] = dc;
        coefficients[63] = i16::from(dc & 1 == 0);
        let expected = reference_idct(&coefficients, &basis);
        let actual = inverse_dct(&block(coefficients));
        assert_peak_error_at_most_one(&actual.samples, &expected);
        assert!(
            actual
                .samples
                .iter()
                .all(|&sample| (-256..=255).contains(&sample))
        );
    }
}

#[test]
fn tracks_the_independent_reference_for_dense_blocks() {
    let basis = reference_basis();
    let mut state = 0x4d59_5df4_d0f3_3173_u64;

    for _ in 0..256 {
        let mut coefficients = [0_i16; 64];
        for coefficient in &mut coefficients {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let value = i32::try_from((state >> 32) & 0x1ff).expect("nine bits fit i32") - 256;
            *coefficient = i16::try_from(value).expect("fixture value fits i16");
        }
        let sum = coefficients
            .iter()
            .map(|&value| i32::from(value))
            .sum::<i32>();
        if sum & 1 == 0 {
            coefficients[63] ^= 1;
        }

        let expected = reference_idct(&coefficients, &basis);
        let actual = inverse_dct(&block(coefficients));
        assert_peak_error_at_most_one(&actual.samples, &expected);
    }
}

#[test]
fn leaves_the_inverse_quantized_input_unchanged() {
    let coefficients = std::array::from_fn(|index| {
        let value = i16::try_from(index).expect("block index fits i16");
        value * 3 - 90
    });
    let input = block(coefficients);
    let original = input;

    let _ = inverse_dct(&input);
    assert_eq!(input, original);
}
