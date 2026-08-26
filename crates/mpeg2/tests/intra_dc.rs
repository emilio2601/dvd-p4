use dvd_p4_mpeg2::{
    AspectRatio, DecodeError, FrameRate, IncompleteError, IntraDcComponent, MalformedError,
    MalformedKind, SequenceParameters, StartCode, StartCodeUnit, StreamPosition, SyntaxContext,
    SyntaxField, decode_intra_dc_block, parse_intra_slice_start, parse_slice_header,
};

#[derive(Debug, Default)]
struct FixtureBits {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl FixtureBits {
    fn push(&mut self, value: u32, width: u8) {
        for shift in (0..width).rev() {
            if self.bit_len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if ((value >> shift) & 1) != 0 {
                self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
            }
            self.bit_len += 1;
        }
    }

    fn finish_padded(mut self) -> Vec<u8> {
        while !self.bit_len.is_multiple_of(8) {
            self.push(0, 1);
        }
        self.bytes
    }
}

fn direct_unit(payload: &[u8]) -> StartCodeUnit<'_> {
    StartCodeUnit {
        start_code: StartCode {
            prefix_offset: 96,
            code: 0x01,
            payload_offset: 100,
        },
        payload,
    }
}

fn parameters() -> SequenceParameters {
    SequenceParameters {
        position: StreamPosition::byte(4),
        width: 720,
        height: 576,
        bit_rate_value: 1,
        vbv_buffer_size_value: 1,
        intra_quantizer_matrix: dvd_p4_mpeg2::IntraQuantizerMatrix::DEFAULT,
        aspect_ratio: AspectRatio::Ratio4By3,
        frame_rate: FrameRate::Fps25,
        frame_rate_extension_n: 0,
        frame_rate_extension_d: 0,
        low_delay: false,
    }
}

// Independently transcribed from H.262 (02/2000), Annex B, Table B.12.
const LUMA_SIZE_FIXTURES: &[(u32, u8, u8)] = &[
    (0b100, 3, 0),
    (0b00, 2, 1),
    (0b01, 2, 2),
    (0b101, 3, 3),
    (0b110, 3, 4),
    (0b1110, 4, 5),
    (0b1_1110, 5, 6),
    (0b11_1110, 6, 7),
    (0b111_1110, 7, 8),
    (0b1111_1110, 8, 9),
    (0b1_1111_1110, 9, 10),
    (0b1_1111_1111, 9, 11),
];

// Independently transcribed from H.262 (02/2000), Annex B, Table B.13.
const CHROMA_SIZE_FIXTURES: &[(u32, u8, u8)] = &[
    (0b00, 2, 0),
    (0b01, 2, 1),
    (0b10, 2, 2),
    (0b110, 3, 3),
    (0b1110, 4, 4),
    (0b1_1110, 5, 5),
    (0b11_1110, 6, 6),
    (0b111_1110, 7, 7),
    (0b1111_1110, 8, 8),
    (0b1_1111_1110, 9, 9),
    (0b11_1111_1110, 10, 10),
    (0b11_1111_1111, 10, 11),
];

#[test]
fn matches_every_independently_transcribed_dc_size_code() {
    for &(component, fixtures) in &[
        (IntraDcComponent::Luma, LUMA_SIZE_FIXTURES),
        (IntraDcComponent::Cb, CHROMA_SIZE_FIXTURES),
        (IntraDcComponent::Cr, CHROMA_SIZE_FIXTURES),
    ] {
        for &(code, code_len, size) in fixtures {
            let mut bits = FixtureBits::default();
            bits.push(code, code_len);
            bits.push(0, size);
            let payload = bits.finish_padded();
            let mut predictors = [128; 3];
            let result =
                decode_intra_dc_block(direct_unit(&payload), 0, component, &mut predictors);
            let expected_differential = if size == 0 {
                0
            } else {
                1_i16 - (1_i16 << size)
            };
            let expected_value = 128_i16 + expected_differential;

            if let Ok(expected_value) = u8::try_from(expected_value) {
                let coefficient = result.expect("in-range independent fixture must decode");
                assert_eq!(coefficient.size, size);
                assert_eq!(coefficient.differential, expected_differential);
                assert_eq!(coefficient.value, expected_value);
                assert_eq!(coefficient.next_bit_offset, usize::from(code_len + size));
                assert_eq!(
                    predictors[component_index(component)],
                    i16::from(expected_value)
                );
            } else {
                assert!(matches!(
                    result,
                    Err(DecodeError::Malformed(MalformedError {
                        kind: MalformedKind::SignedValueOutOfRange {
                            field: SyntaxField::IntraDcCoefficient,
                            actual,
                            ..
                        },
                        ..
                    })) if actual == i32::from(expected_value)
                ));
                assert_eq!(predictors, [128; 3]);
            }
        }
    }
}

#[test]
fn decodes_both_signed_differential_branches_at_their_boundaries() {
    let fixtures = [(0b000_u32, -7_i16), (0b011, -4), (0b100, 4), (0b111, 7)];

    for (raw, expected) in fixtures {
        let mut bits = FixtureBits::default();
        bits.push(0b101, 3); // Luma size 3.
        bits.push(raw, 3);
        let payload = bits.finish_padded();
        let mut predictors = [128; 3];
        let coefficient = decode_intra_dc_block(
            direct_unit(&payload),
            0,
            IntraDcComponent::Luma,
            &mut predictors,
        )
        .expect("signed boundary fixture remains in range");
        assert_eq!(coefficient.differential, expected);
        assert_eq!(coefficient.value, u8::try_from(128 + expected).unwrap());
    }
}

#[test]
fn updates_luma_cb_and_cr_predictors_independently() {
    let mut bits = FixtureBits::default();
    bits.push(0b01, 2); // Luma size 2.
    bits.push(0b11, 2); // +3 -> Y 131.
    bits.push(0b00, 2); // Luma size 1.
    bits.push(0, 1); // -1 -> Y 130.
    bits.push(0b01, 2); // Chroma size 1.
    bits.push(1, 1); // +1 -> Cb 129.
    bits.push(0b01, 2); // Chroma size 1.
    bits.push(0, 1); // -1 -> Cr 127.
    bits.push(0b100, 3); // Luma size 0 -> Y remains 130.
    let payload = bits.finish_padded();
    let unit = direct_unit(&payload);
    let mut predictors = [128; 3];
    let mut offset = 0;

    for &(component, expected) in &[
        (IntraDcComponent::Luma, [131, 128, 128]),
        (IntraDcComponent::Luma, [130, 128, 128]),
        (IntraDcComponent::Cb, [130, 129, 128]),
        (IntraDcComponent::Cr, [130, 129, 127]),
        (IntraDcComponent::Luma, [130, 129, 127]),
    ] {
        let coefficient = decode_intra_dc_block(unit, offset, component, &mut predictors)
            .expect("independent predictor sequence must decode");
        offset = coefficient.next_bit_offset;
        assert_eq!(predictors, expected);
    }
    assert_eq!(offset, 16);
}

#[test]
fn continues_from_the_parsed_first_macroblock_state() {
    let mut bits = FixtureBits::default();
    bits.push(8, 5); // Slice quantizer scale code.
    bits.push(0, 1); // End of extra slice information.
    bits.push(1, 1); // Address increment 1.
    bits.push(1, 1); // Intra macroblock without quantizer update.
    bits.push(0b01, 2); // Luma size 2.
    bits.push(0b10, 2); // +2.
    let payload = bits.finish_padded();
    let unit = direct_unit(&payload);
    let slice = parse_slice_header(unit, 576).expect("independent slice prefix must parse");
    let mut start = parse_intra_slice_start(unit, slice, parameters())
        .expect("independent macroblock prefix must parse");

    let coefficient = decode_intra_dc_block(
        unit,
        start.macroblock.block_bit_offset,
        IntraDcComponent::Luma,
        &mut start.dc_predictors,
    )
    .expect("first luma DC syntax must continue from macroblock state");

    assert_eq!(coefficient.position, StreamPosition::byte(101));
    assert_eq!(coefficient.size, 2);
    assert_eq!(coefficient.differential, 2);
    assert_eq!(coefficient.value, 130);
    assert_eq!(coefficient.next_bit_offset, 12);
    assert_eq!(start.dc_predictors, [130, 128, 128]);
}

#[test]
fn reports_absolute_dc_positions_from_non_byte_aligned_offsets() {
    let mut bits = FixtureBits::default();
    bits.push(0b10101, 5);
    bits.push(0b100, 3); // Luma size 0.
    let payload = bits.finish_padded();
    let mut predictors = [128; 3];
    let coefficient = decode_intra_dc_block(
        direct_unit(&payload),
        5,
        IntraDcComponent::Luma,
        &mut predictors,
    )
    .expect("positioned luma fixture must decode");

    assert_eq!(
        coefficient.position,
        StreamPosition {
            byte_offset: 100,
            bit_offset: 5,
        }
    );
    assert_eq!(coefficient.next_bit_offset, 8);
}

#[test]
fn reports_truncated_luma_and_chroma_vlcs_at_their_start_bits() {
    let fixtures = [
        (
            [0b0000_0011_u8],
            6,
            IntraDcComponent::Luma,
            3,
            2,
            StreamPosition {
                byte_offset: 100,
                bit_offset: 6,
            },
        ),
        (
            [0b0111_1111_u8],
            1,
            IntraDcComponent::Cb,
            8,
            7,
            StreamPosition {
                byte_offset: 100,
                bit_offset: 1,
            },
        ),
    ];

    for (payload, bit_offset, component, needed_bits, remaining_bits, position) in fixtures {
        let mut predictors = [128; 3];
        assert_eq!(
            decode_intra_dc_block(
                direct_unit(&payload),
                bit_offset,
                component,
                &mut predictors,
            ),
            Err(DecodeError::Incomplete(IncompleteError {
                position,
                context: SyntaxContext::Block,
                needed_bits,
                remaining_bits,
            }))
        );
        assert_eq!(predictors, [128; 3]);
    }
}

#[test]
fn reports_a_truncated_differential_at_its_first_bit() {
    let payload = [0b1110_0000]; // Luma size 5 followed by only four bits.
    let mut predictors = [128; 3];
    assert_eq!(
        decode_intra_dc_block(
            direct_unit(&payload),
            0,
            IntraDcComponent::Luma,
            &mut predictors,
        ),
        Err(DecodeError::Incomplete(IncompleteError {
            position: StreamPosition {
                byte_offset: 100,
                bit_offset: 4,
            },
            context: SyntaxContext::Block,
            needed_bits: 5,
            remaining_bits: 4,
        }))
    );
    assert_eq!(predictors, [128; 3]);
}

#[test]
fn rejects_out_of_range_dc_values_without_updating_predictors() {
    for (raw, actual) in [(0_u32, -127_i32), (128, 256)] {
        let mut bits = FixtureBits::default();
        bits.push(0b111_1110, 7); // Luma size 8.
        bits.push(raw, 8);
        let payload = bits.finish_padded();
        let mut predictors = [128; 3];

        assert_eq!(
            decode_intra_dc_block(
                direct_unit(&payload),
                0,
                IntraDcComponent::Luma,
                &mut predictors,
            ),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition::byte(100),
                context: SyntaxContext::Block,
                kind: MalformedKind::SignedValueOutOfRange {
                    field: SyntaxField::IntraDcCoefficient,
                    minimum: 0,
                    maximum: 255,
                    actual,
                },
            }))
        );
        assert_eq!(predictors, [128; 3]);
    }
}

const fn component_index(component: IntraDcComponent) -> usize {
    match component {
        IntraDcComponent::Luma => 0,
        IntraDcComponent::Cb => 1,
        IntraDcComponent::Cr => 2,
    }
}
