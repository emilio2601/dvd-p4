use dvd_p4_mpeg2::{
    IntraBlock, IntraDcCoefficient, IntraDcComponent, IntraDcPrecision, IntraQuantizationSettings,
    IntraQuantizerMatrix, InverseQuantizationError, InverseQuantizedIntraBlock,
    InverseQuantizedNonIntraBlock, NonIntraBlock, NonIntraQuantizerMatrix, QuantizerScaleType,
    StreamPosition, inverse_quantize_intra_block, inverse_quantize_intra_dc_only,
    inverse_quantize_non_intra_block,
};

fn fixture_block(coefficients: [i16; 64]) -> IntraBlock {
    let non_zero_count = coefficients.iter().filter(|&&value| value != 0).count();
    IntraBlock {
        dc: IntraDcCoefficient {
            position: StreamPosition::byte(400),
            component: IntraDcComponent::Luma,
            size: 0,
            differential: 0,
            value: coefficients[0],
            next_bit_offset: 3,
        },
        coefficients,
        non_zero_count: u8::try_from(non_zero_count).expect("an 8x8 block has at most 64 values"),
        next_bit_offset: 5,
    }
}

#[test]
fn coefficient_blocks_preserve_simd_alignment() {
    assert_eq!(core::mem::align_of::<NonIntraBlock>(), 16);
    assert_eq!(core::mem::align_of::<InverseQuantizedIntraBlock>(), 16);
    assert_eq!(core::mem::align_of::<InverseQuantizedNonIntraBlock>(), 16);
}

#[test]
fn applies_non_intra_sign_term_matrix_and_mismatch_control() {
    let mut coefficients = [0_i16; 64];
    coefficients[0] = 1;
    coefficients[1] = -1;
    let block = NonIntraBlock {
        coefficients,
        non_zero_count: 2,
        non_zero_mask: 0b11,
        next_bit_offset: 4,
    };
    let reconstructed = inverse_quantize_non_intra_block(
        &block,
        1,
        &NonIntraQuantizerMatrix::DEFAULT,
        QuantizerScaleType::Linear,
    )
    .expect("minimum quantizer scale is valid");
    assert_eq!(reconstructed.coefficients[0], 3);
    assert_eq!(reconstructed.coefficients[1], -3);
    assert_eq!(reconstructed.coefficients[63], 1);
}

#[test]
fn reconstructs_dc_signed_ac_and_truncates_toward_zero() {
    let mut quantized = [0_i16; 64];
    quantized[0] = 128;
    quantized[1] = 2;
    quantized[2] = -1;
    quantized[16] = 1;
    let block = fixture_block(quantized);

    let reconstructed =
        inverse_quantize_intra_block(&block, 1, IntraQuantizationSettings::default())
            .expect("minimum scale code must be valid");
    let mut expected = [0_i16; 64];
    expected[0] = 1024;
    expected[1] = 4;
    expected[2] = -2;
    expected[16] = 2;
    expected[63] = 1;
    assert_eq!(reconstructed.coefficients, expected);
}

#[test]
fn applies_both_linear_quantizer_scale_boundaries() {
    let mut quantized = [0_i16; 64];
    quantized[1] = 1;
    let block = fixture_block(quantized);

    let minimum = inverse_quantize_intra_block(&block, 1, IntraQuantizationSettings::default())
        .expect("scale code 1 must be valid");
    assert_eq!(minimum.coefficients[1], 2);
    assert_eq!(minimum.coefficients[63], 1);

    let maximum = inverse_quantize_intra_block(&block, 31, IntraQuantizationSettings::default())
        .expect("scale code 31 must be valid");
    assert_eq!(maximum.coefficients[1], 62);
    assert_eq!(maximum.coefficients[63], 1);
}

#[test]
fn rejects_out_of_range_scale_codes_without_mutating_input() {
    let mut quantized = [0_i16; 64];
    quantized[0] = 128;
    quantized[4] = -7;
    let block = fixture_block(quantized);
    let original = block;

    for quantizer_scale_code in [0_u8, 32, u8::MAX] {
        assert_eq!(
            inverse_quantize_intra_block(
                &block,
                quantizer_scale_code,
                IntraQuantizationSettings::default(),
            ),
            Err(InverseQuantizationError {
                quantizer_scale_code,
            })
        );
        assert_eq!(block, original);
    }
}

#[test]
fn saturates_both_bounds_and_preserves_an_odd_sum() {
    let mut quantized = [0_i16; 64];
    quantized[61] = -2047;
    quantized[62] = 2047;
    let block = fixture_block(quantized);

    let reconstructed =
        inverse_quantize_intra_block(&block, 31, IntraQuantizationSettings::default())
            .expect("maximum scale code must be valid");
    assert_eq!(reconstructed.coefficients[61], -2048);
    assert_eq!(reconstructed.coefficients[62], 2047);
    assert_eq!(reconstructed.coefficients[63], 0);
    assert_eq!(
        reconstructed
            .coefficients
            .iter()
            .map(|&value| i32::from(value))
            .sum::<i32>(),
        -1
    );
}

#[test]
fn adjusts_coefficient_63_when_the_saturated_sum_is_even() {
    let mut quantized = [0_i16; 64];
    quantized[63] = 1;
    let block = fixture_block(quantized);

    let reconstructed =
        inverse_quantize_intra_block(&block, 1, IntraQuantizationSettings::default())
            .expect("minimum scale code must be valid");
    assert_eq!(reconstructed.coefficients[63], 11);
    assert_eq!(
        reconstructed
            .coefficients
            .iter()
            .map(|&value| i32::from(value))
            .sum::<i32>(),
        11
    );
}

#[test]
fn adjusts_coefficient_63_after_upper_boundary_saturation() {
    let mut quantized = [0_i16; 64];
    quantized[2] = 1;
    quantized[63] = 2047;
    let block = fixture_block(quantized);

    let reconstructed =
        inverse_quantize_intra_block(&block, 31, IntraQuantizationSettings::default())
            .expect("maximum scale code must be valid");
    assert_eq!(reconstructed.coefficients[2], 73);
    assert_eq!(reconstructed.coefficients[63], 2046);
}

#[test]
fn adjusts_coefficient_63_after_lower_boundary_saturation() {
    let mut quantized = [0_i16; 64];
    quantized[63] = -2047;
    let block = fixture_block(quantized);

    let reconstructed =
        inverse_quantize_intra_block(&block, 31, IntraQuantizationSettings::default())
            .expect("maximum scale code must be valid");
    assert_eq!(reconstructed.coefficients[63], -2047);
}

#[test]
fn matches_an_independent_dense_default_matrix_fixture() {
    // Independently calculated from ITU-T H.262 (02/2000), clauses 4.1,
    // 6.3.11, and 7.4, for QF[v][u] = 1 and quantizer_scale_code = 1.
    let block = fixture_block([1_i16; 64]);
    let expected = [
        8, 2, 2, 2, 3, 3, 3, 4, 2, 2, 2, 3, 3, 3, 4, 4, 2, 2, 3, 3, 3, 4, 4, 4, 2, 2, 3, 3, 3, 4,
        4, 5, 2, 3, 3, 3, 4, 4, 5, 6, 3, 3, 3, 4, 4, 5, 6, 7, 3, 3, 3, 4, 4, 5, 7, 8, 3, 3, 4, 4,
        5, 7, 8, 10,
    ];

    let reconstructed =
        inverse_quantize_intra_block(&block, 1, IntraQuantizationSettings::default())
            .expect("minimum scale code must be valid");
    assert_eq!(reconstructed.coefficients, expected);
    assert_eq!(
        reconstructed
            .coefficients
            .iter()
            .map(|&value| i32::from(value))
            .sum::<i32>(),
        247
    );
}

#[test]
fn custom_raster_weights_change_only_corresponding_ac_coefficients() {
    let mut weights = [16_u8; 64];
    weights[0] = 8;
    weights[1] = 32;
    weights[8] = 64;
    let matrix = IntraQuantizerMatrix::from_raster_order(weights)
        .expect("independent non-zero matrix with DC weight eight is valid");

    let mut quantized = [0_i16; 64];
    quantized[0] = 128;
    quantized[1] = 2;
    quantized[8] = -1;
    let block = fixture_block(quantized);
    let reconstructed = inverse_quantize_intra_block(
        &block,
        3,
        IntraQuantizationSettings {
            matrix: &matrix,
            ..IntraQuantizationSettings::default()
        },
    )
    .expect("scale code three is valid");

    let mut expected = [0_i16; 64];
    expected[0] = 1_024;
    expected[1] = 24;
    expected[8] = -24;
    expected[63] = 1;
    assert_eq!(reconstructed.coefficients, expected);
}

#[test]
fn default_settings_match_the_explicit_default_matrix_path() {
    let mut quantized = [0_i16; 64];
    quantized[0] = 91;
    quantized[1] = -17;
    quantized[7] = 23;
    quantized[63] = -4;
    let block = fixture_block(quantized);

    assert_eq!(
        inverse_quantize_intra_block(&block, 11, IntraQuantizationSettings::default()),
        inverse_quantize_intra_block(
            &block,
            11,
            IntraQuantizationSettings {
                matrix: &IntraQuantizerMatrix::DEFAULT,
                scale_type: QuantizerScaleType::Linear,
                dc_precision: IntraDcPrecision::EightBit,
            },
        )
    );
}

#[test]
fn applies_every_independently_listed_non_linear_scale() {
    // Independently transcribed from ITU-T H.262 (02/2000), Table 7-6.
    // Uniform AC weights make coefficient 1 equal the selected scale when its
    // quantized level is one; this does not reuse the production lookup table.
    let expected_scales = [
        1_i16, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56,
        64, 72, 80, 88, 96, 104, 112,
    ];
    let mut weights = [16_u8; 64];
    weights[0] = 8;
    let matrix = IntraQuantizerMatrix::from_raster_order(weights)
        .expect("independent uniform matrix is valid");
    let mut quantized = [0_i16; 64];
    quantized[1] = 1;
    let block = fixture_block(quantized);

    for (index, expected_scale) in expected_scales.into_iter().enumerate() {
        let code = u8::try_from(index + 1).expect("scale-code fixture fits five bits");
        let reconstructed = inverse_quantize_intra_block(
            &block,
            code,
            IntraQuantizationSettings {
                matrix: &matrix,
                scale_type: QuantizerScaleType::NonLinear,
                ..IntraQuantizationSettings::default()
            },
        )
        .expect("codes one through 31 are valid");
        assert_eq!(
            reconstructed.coefficients[1], expected_scale,
            "scale code {code}"
        );
        let expected_mismatch = i16::from(expected_scale & 1 == 0);
        assert_eq!(
            reconstructed.coefficients[63], expected_mismatch,
            "mismatch control for scale code {code}"
        );
    }
}

#[test]
fn non_linear_path_preserves_scale_code_validation_and_input() {
    let mut quantized = [0_i16; 64];
    quantized[0] = 128;
    quantized[4] = -7;
    let block = fixture_block(quantized);
    let original = block;

    for quantizer_scale_code in [0_u8, 32, u8::MAX] {
        assert_eq!(
            inverse_quantize_intra_block(
                &block,
                quantizer_scale_code,
                IntraQuantizationSettings {
                    scale_type: QuantizerScaleType::NonLinear,
                    ..IntraQuantizationSettings::default()
                },
            ),
            Err(InverseQuantizationError {
                quantizer_scale_code,
            })
        );
        assert_eq!(block, original);
    }
}

#[test]
fn applies_every_intra_dc_precision_multiplier() {
    // Independently transcribed from ITU-T H.262 (02/2000), second edition,
    // Table 7-4. Each precision's predictor reset value represents the same
    // nominal sample level and therefore reconstructs to 1024.
    let fixtures = [
        (IntraDcPrecision::EightBit, 128_i16, 8_i16),
        (IntraDcPrecision::NineBit, 256, 4),
        (IntraDcPrecision::TenBit, 512, 2),
        (IntraDcPrecision::ElevenBit, 1_024, 1),
    ];

    for (precision, quantized_dc, multiplier) in fixtures {
        let mut quantized = [0_i16; 64];
        quantized[0] = quantized_dc;
        let block = fixture_block(quantized);
        let reconstructed = inverse_quantize_intra_block(
            &block,
            1,
            IntraQuantizationSettings {
                dc_precision: precision,
                ..IntraQuantizationSettings::default()
            },
        )
        .expect("minimum scale code is valid");
        assert_eq!(reconstructed.coefficients[0], quantized_dc * multiplier);
        assert_eq!(reconstructed.coefficients[0], 1_024);
        assert_eq!(reconstructed.coefficients[63], 1);
    }
}

#[test]
fn precision_dc_boundaries_obey_saturation_and_mismatch_control() {
    let fixtures = [
        (IntraDcPrecision::EightBit, 255_i16, 2_040_i16, 1_i16),
        (IntraDcPrecision::NineBit, 511, 2_044, 1),
        (IntraDcPrecision::TenBit, 1_023, 2_046, 1),
        (IntraDcPrecision::ElevenBit, 2_047, 2_047, 0),
    ];

    for (precision, quantized_dc, expected_dc, expected_mismatch) in fixtures {
        let mut quantized = [0_i16; 64];
        quantized[0] = quantized_dc;
        let block = fixture_block(quantized);
        let reconstructed = inverse_quantize_intra_block(
            &block,
            31,
            IntraQuantizationSettings {
                scale_type: QuantizerScaleType::NonLinear,
                dc_precision: precision,
                ..IntraQuantizationSettings::default()
            },
        )
        .expect("maximum scale code is valid");
        assert_eq!(reconstructed.coefficients[0], expected_dc);
        assert_eq!(reconstructed.coefficients[63], expected_mismatch);
        let sum = reconstructed
            .coefficients
            .iter()
            .map(|&value| i32::from(value))
            .sum::<i32>();
        assert_eq!(sum & 1, 1);
    }
}

#[test]
fn precision_path_saturates_dc_before_mismatch_control() {
    let mut quantized = [0_i16; 64];
    quantized[0] = i16::MAX;
    let block = fixture_block(quantized);

    for precision in [
        IntraDcPrecision::EightBit,
        IntraDcPrecision::NineBit,
        IntraDcPrecision::TenBit,
        IntraDcPrecision::ElevenBit,
    ] {
        let reconstructed = inverse_quantize_intra_block(
            &block,
            1,
            IntraQuantizationSettings {
                dc_precision: precision,
                ..IntraQuantizationSettings::default()
            },
        )
        .expect("minimum scale code is valid");
        assert_eq!(reconstructed.coefficients[0], 2_047);
        assert_eq!(reconstructed.coefficients[63], 0);
    }
}

#[test]
fn dc_only_quantizer_matches_general_path_for_every_input_and_precision() {
    for precision in [
        IntraDcPrecision::EightBit,
        IntraDcPrecision::NineBit,
        IntraDcPrecision::TenBit,
        IntraDcPrecision::ElevenBit,
    ] {
        let settings = IntraQuantizationSettings {
            dc_precision: precision,
            ..IntraQuantizationSettings::default()
        };
        for quantized_dc in i16::MIN..=i16::MAX {
            let mut coefficients = [0_i16; 64];
            coefficients[0] = quantized_dc;
            let block = fixture_block(coefficients);
            assert_eq!(
                inverse_quantize_intra_dc_only(&block, 1, settings),
                inverse_quantize_intra_block(&block, 1, settings),
                "precision {precision:?}, quantized DC {quantized_dc}"
            );
        }
    }
}
