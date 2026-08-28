use dvd_p4_mpeg2::{
    AspectRatio, CoefficientScan, DecodeError, DecodeLimits, FrameLayout, FrameRate,
    FrameStorageError, IntraDcPrecision, IntraQuantizerMatrix, IntraSliceContext,
    IntraSliceDecodeError, IntraVlcFormat, MalformedError, MalformedKind,
    PictureBlockCodingOptions, QuantizerScaleType, SequenceParameters, StartCode, StartCodeUnit,
    StreamPosition, SyntaxContext, SyntaxField, decode_intra_slice, parse_slice_header,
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

    fn into_padded_bytes(mut self) -> Vec<u8> {
        while !self.bit_len.is_multiple_of(8) {
            self.push(0, 1);
        }
        self.bytes
    }
}

fn unit(code: u8, payload: &[u8]) -> StartCodeUnit<'_> {
    StartCodeUnit {
        start_code: StartCode {
            prefix_offset: 96,
            code,
            payload_offset: 100,
        },
        payload,
    }
}

fn layout(width: u16, height: u16) -> FrameLayout {
    let sequence = SequenceParameters {
        position: StreamPosition::byte(4),
        width,
        height,
        bit_rate_value: 1,
        vbv_buffer_size_value: 1,
        intra_quantizer_matrix: dvd_p4_mpeg2::IntraQuantizerMatrix::DEFAULT,
        non_intra_quantizer_matrix: dvd_p4_mpeg2::NonIntraQuantizerMatrix::DEFAULT,
        aspect_ratio: AspectRatio::Ratio4By3,
        progressive_sequence: true,
        frame_rate: FrameRate::Fps25,
        frame_rate_extension_n: 0,
        frame_rate_extension_d: 0,
        low_delay: false,
    };
    FrameLayout::for_sequence(sequence, DecodeLimits::default())
        .expect("fixture dimensions fit the default frame limit")
}

fn push_slice_header(bits: &mut FixtureBits, quantizer_scale_code: u32) {
    bits.push(quantizer_scale_code, 5);
    bits.push(0, 1); // extra_bit_slice
}

fn push_intra_header(bits: &mut FixtureBits, address_code: u32, address_bits: u8) {
    bits.push(address_code, address_bits);
    bits.push(1, 1); // I-picture macroblock_type: intra without quantizer update.
}

fn push_intra_quant_header(
    bits: &mut FixtureBits,
    address_code: u32,
    address_bits: u8,
    quantizer_scale_code: u32,
) {
    bits.push(address_code, address_bits);
    bits.push(0b01, 2); // I-picture macroblock_type: intra with quantizer update.
    bits.push(quantizer_scale_code, 5);
}

fn push_luma_zero_difference(bits: &mut FixtureBits) {
    bits.push(0b100, 3); // Table B.12 dct_dc_size = 0.
    bits.push(0b10, 2); // Table B.14 end_of_block.
}

fn push_chroma_zero_difference(bits: &mut FixtureBits) {
    bits.push(0b00, 2); // Table B.13 dct_dc_size = 0.
    bits.push(0b10, 2); // Table B.14 end_of_block.
}

fn push_neutral_blocks(bits: &mut FixtureBits) {
    for _ in 0..4 {
        push_luma_zero_difference(bits);
    }
    push_chroma_zero_difference(bits);
    push_chroma_zero_difference(bits);
}

fn push_first_macroblock_with_component_differentials(bits: &mut FixtureBits) {
    // Luma differential -28: size 5, code 1110, differential bits 00011.
    bits.push(0b1110, 4);
    bits.push(0b00011, 5);
    bits.push(0b10, 2);
    for _ in 0..3 {
        push_luma_zero_difference(bits);
    }

    // Cb differential -18: size 5, code 11110, differential bits 01101.
    bits.push(0b1_1110, 5);
    bits.push(0b0_1101, 5);
    bits.push(0b10, 2);

    // Cr differential -8: size 4, code 1110, differential bits 0111.
    bits.push(0b1110, 4);
    bits.push(0b0111, 4);
    bits.push(0b10, 2);
}

fn push_carried_blocks_with_horizontal_ac(bits: &mut FixtureBits) {
    bits.push(0b100, 3); // Luma DC size zero: carry the preceding value 100.
    bits.push(0b00_0001, 6); // Table B.14 escape.
    bits.push(0, 6); // Run zero selects scan coefficient one.
    bits.push(100, 12); // Positive signed_level 100.
    bits.push(0b10, 2);
    for _ in 0..3 {
        push_luma_zero_difference(bits);
    }
    push_chroma_zero_difference(bits);
    push_chroma_zero_difference(bits);
}

#[test]
fn decodes_two_macroblocks_with_predictor_and_quantizer_continuation() {
    let mut bits = FixtureBits::default();
    push_slice_header(&mut bits, 8);
    push_intra_header(&mut bits, 1, 1);
    push_first_macroblock_with_component_differentials(&mut bits);
    push_intra_quant_header(&mut bits, 1, 1, 1);
    push_carried_blocks_with_horizontal_ac(&mut bits);
    let expected_next_bit_offset = bits.bit_len;
    let payload = bits.into_padded_bytes();
    let unit = unit(0x01, &payload);
    let slice = parse_slice_header(unit, 16).expect("independent slice header is valid");
    let layout = layout(32, 16);
    let mut frame = vec![0; layout.allocation_len()];

    let decoded = decode_intra_slice(unit, slice, IntraSliceContext::new(layout), &mut frame)
        .expect("two complete adjacent macroblocks must decode");

    assert_eq!(decoded.first_macroblock_address, 0);
    assert_eq!(decoded.last_macroblock_address, 1);
    assert_eq!(decoded.macroblock_count, 2);
    assert_eq!(decoded.quantizer_scale_code, 1);
    assert_eq!(decoded.next_bit_offset, expected_next_bit_offset);

    assert_eq!(&frame[..16], &[100; 16]);
    assert_eq!(
        &frame[16..32],
        &[
            135, 129, 120, 107, 93, 80, 71, 65, 100, 100, 100, 100, 100, 100, 100, 100
        ]
    );
    assert_eq!(&frame[256..288], &[100; 32]);
    assert_eq!(&frame[512..520], &[110; 8]);
    assert_eq!(&frame[520..528], &[110; 8]);
    assert_eq!(&frame[640..648], &[120; 8]);
    assert_eq!(&frame[648..656], &[120; 8]);
}

#[test]
fn applies_a_custom_matrix_through_slice_reconstruction() {
    let mut bits = FixtureBits::default();
    push_slice_header(&mut bits, 8);
    push_intra_header(&mut bits, 1, 1);
    push_first_macroblock_with_component_differentials(&mut bits);
    push_intra_quant_header(&mut bits, 1, 1, 1);
    push_carried_blocks_with_horizontal_ac(&mut bits);
    let payload = bits.into_padded_bytes();
    let unit = unit(0x01, &payload);
    let slice = parse_slice_header(unit, 16).expect("independent slice header is valid");
    let layout = layout(32, 16);

    let mut weights = [16_u8; 64];
    weights[0] = 8;
    weights[1] = 32;
    let matrix = IntraQuantizerMatrix::from_raster_order(weights)
        .expect("independent matrix obeys the intra constraints");
    let mut frame = vec![0; layout.allocation_len()];
    decode_intra_slice(
        unit,
        slice,
        IntraSliceContext {
            layout,
            intra_quantizer_matrix: &matrix,
            ..IntraSliceContext::new(layout)
        },
        &mut frame,
    )
    .expect("custom weights must reach all reconstructed blocks");

    assert_eq!(
        &frame[16..32],
        &[
            169, 159, 139, 114, 86, 61, 41, 31, 100, 100, 100, 100, 100, 100, 100, 100,
        ]
    );
    assert_eq!(&frame[..16], &[100; 16]);
    assert_eq!(&frame[256..288], &[100; 32]);
    assert_eq!(&frame[512..528], &[110; 16]);
    assert_eq!(&frame[640..656], &[120; 16]);
}

#[test]
fn applies_all_picture_signalled_intra_options_through_slice_reconstruction() {
    let mut bits = FixtureBits::default();
    push_slice_header(&mut bits, 8);
    push_intra_header(&mut bits, 1, 1);

    // H.262 (02/2000) Tables B.12/B.15: zero luma DC difference,
    // run zero/level one, positive sign, then alternate-table EOB.
    bits.push(0b100, 3);
    bits.push(0b10, 2);
    bits.push(0, 1);
    bits.push(0b0110, 4);
    for _ in 0..3 {
        bits.push(0b100, 3);
        bits.push(0b0110, 4);
    }
    for _ in 0..2 {
        bits.push(0b00, 2);
        bits.push(0b0110, 4);
    }

    let payload = bits.into_padded_bytes();
    let unit = unit(0x01, &payload);
    let slice = parse_slice_header(unit, 16).expect("independent slice header is valid");
    let layout = layout(16, 16);
    let mut frame = vec![0; layout.allocation_len()];
    decode_intra_slice(
        unit,
        slice,
        IntraSliceContext {
            layout,
            intra_quantizer_matrix: &IntraQuantizerMatrix::DEFAULT,
            quantizer_scale_type: QuantizerScaleType::Linear,
            options: PictureBlockCodingOptions {
                dc_precision: IntraDcPrecision::ElevenBit,
                vlc_format: IntraVlcFormat::Alternate,
                scan: CoefficientScan::Alternate,
            },
        },
        &mut frame,
    )
    .expect("all picture-signalled intra options must reach the scalar kernels");

    let top_rows = frame[..128].as_chunks::<16>().0;
    assert!(top_rows.iter().all(|row| {
        let minimum = *row[..8].iter().min().expect("block row is non-empty");
        let maximum = *row[..8].iter().max().expect("block row is non-empty");
        minimum.abs_diff(maximum) <= 1
    }));
    assert!(top_rows.windows(2).any(|rows| rows[0][0] != rows[1][0]));
    assert!(
        top_rows
            .iter()
            .all(|row| row[8..].iter().all(|sample| *sample == 128))
    );
    assert!(frame[128..].iter().all(|sample| *sample == 128));
}

#[test]
fn permits_a_partial_row_slice_and_extra_zero_bytes() {
    let mut bits = FixtureBits::default();
    push_slice_header(&mut bits, 8);
    push_intra_header(&mut bits, 0b011, 3); // First address increment two.
    push_neutral_blocks(&mut bits);
    bits.push(0, 16); // Legal zero_byte stuffing before the next start code.
    let payload = bits.into_padded_bytes();
    let unit = unit(0x01, &payload);
    let slice = parse_slice_header(unit, 16).expect("independent slice header is valid");
    let layout = layout(32, 16);
    let mut frame = vec![0xee; layout.allocation_len()];

    let decoded = decode_intra_slice(unit, slice, IntraSliceContext::new(layout), &mut frame)
        .expect("a slice may begin at the second macroblock in its row");

    assert_eq!(
        (
            decoded.first_macroblock_address,
            decoded.last_macroblock_address
        ),
        (1, 1)
    );
    assert_eq!(decoded.macroblock_count, 1);
    for row in frame[..512].as_chunks::<32>().0 {
        assert_eq!(&row[..16], &[0xee; 16]);
        assert_eq!(&row[16..], &[128; 16]);
    }
    for row in frame[512..640].as_chunks::<16>().0 {
        assert_eq!(&row[..8], &[0xee; 8]);
        assert_eq!(&row[8..], &[128; 8]);
    }
    for row in frame[640..768].as_chunks::<16>().0 {
        assert_eq!(&row[..8], &[0xee; 8]);
        assert_eq!(&row[8..], &[128; 8]);
    }
}

#[test]
fn resets_dc_predictors_for_each_slice() {
    let layout = layout(32, 16);
    let mut frame = vec![0; layout.allocation_len()];

    let mut first_bits = FixtureBits::default();
    push_slice_header(&mut first_bits, 8);
    push_intra_header(&mut first_bits, 1, 1);
    push_first_macroblock_with_component_differentials(&mut first_bits);
    let first_payload = first_bits.into_padded_bytes();
    let first_unit = unit(0x01, &first_payload);
    let first_slice = parse_slice_header(first_unit, 16).expect("first slice header is valid");
    decode_intra_slice(
        first_unit,
        first_slice,
        IntraSliceContext::new(layout),
        &mut frame,
    )
    .expect("first slice must decode");

    let mut second_bits = FixtureBits::default();
    push_slice_header(&mut second_bits, 8);
    push_intra_header(&mut second_bits, 0b011, 3);
    push_neutral_blocks(&mut second_bits);
    let second_payload = second_bits.into_padded_bytes();
    let second_unit = unit(0x01, &second_payload);
    let second_slice = parse_slice_header(second_unit, 16).expect("second slice header is valid");
    decode_intra_slice(
        second_unit,
        second_slice,
        IntraSliceContext::new(layout),
        &mut frame,
    )
    .expect("second slice must decode with reset predictors");

    assert_eq!(&frame[..16], &[100; 16]);
    assert_eq!(&frame[16..32], &[128; 16]);
    assert_eq!(&frame[512..520], &[110; 8]);
    assert_eq!(&frame[520..528], &[128; 8]);
    assert_eq!(&frame[640..648], &[120; 8]);
    assert_eq!(&frame[648..656], &[128; 8]);
}

#[test]
fn rejects_a_skipped_intra_macroblock_before_writing_its_region() {
    let mut bits = FixtureBits::default();
    push_slice_header(&mut bits, 8);
    push_intra_header(&mut bits, 1, 1);
    push_neutral_blocks(&mut bits);
    push_intra_header(&mut bits, 0b011, 3); // Later increment two is forbidden.
    let payload = bits.into_padded_bytes();
    let unit = unit(0x01, &payload);
    let slice = parse_slice_header(unit, 16).expect("independent slice header is valid");
    let layout = layout(32, 16);
    let mut frame = vec![0x2a; layout.allocation_len()];

    let error = decode_intra_slice(unit, slice, IntraSliceContext::new(layout), &mut frame)
        .expect_err("non-scalable I-pictures cannot skip macroblocks");

    assert!(matches!(
        error,
        IntraSliceDecodeError::Syntax(DecodeError::Malformed(MalformedError {
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::ValueOutOfRange {
                field: SyntaxField::MacroblockAddressIncrement,
                minimum: 1,
                maximum: 1,
                actual: 2,
            },
            ..
        }))
    ));
    assert_eq!(&frame[..16], &[128; 16]);
    assert_eq!(&frame[16..32], &[0x2a; 16]);
}

#[test]
fn leaves_a_truncated_later_macroblock_unwritten() {
    let mut bits = FixtureBits::default();
    push_slice_header(&mut bits, 8);
    push_intra_header(&mut bits, 1, 1);
    push_neutral_blocks(&mut bits);
    push_intra_header(&mut bits, 1, 1);
    bits.push(0b100, 3); // Luma DC size zero.
    bits.push(0, 1); // Truncated AC VLC prefix.
    let payload = bits.into_padded_bytes();
    let unit = unit(0x01, &payload);
    let slice = parse_slice_header(unit, 16).expect("independent slice header is valid");
    let layout = layout(32, 16);
    let mut frame = vec![0x2a; layout.allocation_len()];

    let error = decode_intra_slice(unit, slice, IntraSliceContext::new(layout), &mut frame)
        .expect_err("the second macroblock is truncated");

    assert!(matches!(
        error,
        IntraSliceDecodeError::Syntax(DecodeError::Incomplete(_))
    ));
    assert_eq!(&frame[..16], &[128; 16]);
    assert_eq!(&frame[16..32], &[0x2a; 16]);
}

#[test]
fn rejects_nonzero_start_code_padding_after_the_completed_macroblock() {
    let mut bits = FixtureBits::default();
    push_slice_header(&mut bits, 8);
    push_intra_header(&mut bits, 1, 1);
    push_neutral_blocks(&mut bits);
    bits.push(0, 23);
    bits.push(1, 1);
    let payload = bits.into_padded_bytes();
    let unit = unit(0x01, &payload);
    let slice = parse_slice_header(unit, 16).expect("independent slice header is valid");
    let layout = layout(16, 16);
    let mut frame = vec![0x2a; layout.allocation_len()];

    assert!(matches!(
        decode_intra_slice(unit, slice, IntraSliceContext::new(layout), &mut frame),
        Err(IntraSliceDecodeError::Syntax(DecodeError::Malformed(
            MalformedError {
                context: SyntaxContext::Macroblock,
                kind: MalformedKind::NonZeroPadding,
                ..
            }
        )))
    ));
    assert_eq!(&frame[..16], &[128; 16]);
}

#[test]
fn rejects_a_short_frame_before_mutating_it() {
    let mut bits = FixtureBits::default();
    push_slice_header(&mut bits, 8);
    push_intra_header(&mut bits, 1, 1);
    push_neutral_blocks(&mut bits);
    let payload = bits.into_padded_bytes();
    let unit = unit(0x01, &payload);
    let slice = parse_slice_header(unit, 16).expect("independent slice header is valid");
    let layout = layout(16, 16);
    let mut frame = vec![0x6d; 383];
    let original = frame.clone();

    assert_eq!(
        decode_intra_slice(unit, slice, IntraSliceContext::new(layout), &mut frame),
        Err(IntraSliceDecodeError::FrameStorage(
            FrameStorageError::FrameTooShort {
                required: 384,
                actual: 383,
            }
        ))
    );
    assert_eq!(frame, original);
}
