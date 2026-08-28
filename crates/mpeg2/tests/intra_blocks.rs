use dvd_p4_mpeg2::{
    CoefficientScan, DecodeError, IncompleteError, IntraDcComponent, IntraVlcFormat,
    MalformedError, MalformedKind, PictureBlockCodingOptions, StartCode, StartCodeUnit,
    StreamPosition, SyntaxContext, SyntaxField, decode_intra_block,
    decode_intra_block_with_options, decode_non_intra_block,
};

#[derive(Debug, Default)]
struct FixtureBits {
    bytes: Vec<u8>,
    bit_len: usize,
}

#[test]
fn decodes_non_intra_first_coefficient_and_following_eob() {
    let mut bits = FixtureBits::default();
    bits.push(0b10, 2); // dct_coeff_first: run zero, level +1
    bits.push(0b10, 2); // dct_coeff_next: end_of_block
    let payload = bits.finish_padded();
    let block = decode_non_intra_block(direct_unit(&payload), 0, CoefficientScan::ZigZag)
        .expect("independent non-intra first coefficient is complete");
    assert_eq!(block.coefficients[0], 1);
    assert!(block.coefficients[1..].iter().all(|value| *value == 0));
    assert_eq!(block.non_zero_count, 1);
    assert_eq!(block.next_bit_offset, 4);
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

// Independently transcribed from H.262 (02/2000), Annex B, Table B.14.
// Codes exclude the trailing sign bit, which each fixture appends separately.
const NORMAL_AC_FIXTURES: &[(u32, u8, u8, i16)] = &[
    (0b11, 2, 0, 1),
    (0b011, 3, 1, 1),
    (0b0100, 4, 0, 2),
    (0b0101, 4, 2, 1),
    (0b0_0101, 5, 0, 3),
    (0b0_0111, 5, 3, 1),
    (0b0_0110, 5, 4, 1),
    (0b00_0110, 6, 1, 2),
    (0b00_0111, 6, 5, 1),
    (0b00_0101, 6, 6, 1),
    (0b00_0100, 6, 7, 1),
    (0b000_0110, 7, 0, 4),
    (0b000_0100, 7, 2, 2),
    (0b000_0111, 7, 8, 1),
    (0b000_0101, 7, 9, 1),
    (0b0010_0110, 8, 0, 5),
    (0b0010_0001, 8, 0, 6),
    (0b0010_0101, 8, 1, 3),
    (0b0010_0100, 8, 3, 2),
    (0b0010_0111, 8, 10, 1),
    (0b0010_0011, 8, 11, 1),
    (0b0010_0010, 8, 12, 1),
    (0b0010_0000, 8, 13, 1),
    (0b00_0000_1010, 10, 0, 7),
    (0b00_0000_1100, 10, 1, 4),
    (0b00_0000_1011, 10, 2, 3),
    (0b00_0000_1111, 10, 4, 2),
    (0b00_0000_1001, 10, 5, 2),
    (0b00_0000_1110, 10, 14, 1),
    (0b00_0000_1101, 10, 15, 1),
    (0b00_0000_1000, 10, 16, 1),
    (0b0000_0001_1101, 12, 0, 8),
    (0b0000_0001_1000, 12, 0, 9),
    (0b0000_0001_0011, 12, 0, 10),
    (0b0000_0001_0000, 12, 0, 11),
    (0b0000_0001_1011, 12, 1, 5),
    (0b0000_0001_0100, 12, 2, 4),
    (0b0000_0001_1100, 12, 3, 3),
    (0b0000_0001_0010, 12, 4, 3),
    (0b0000_0001_1110, 12, 6, 2),
    (0b0000_0001_0101, 12, 7, 2),
    (0b0000_0001_0001, 12, 8, 2),
    (0b0000_0001_1111, 12, 17, 1),
    (0b0000_0001_1010, 12, 18, 1),
    (0b0000_0001_1001, 12, 19, 1),
    (0b0000_0001_0111, 12, 20, 1),
    (0b0000_0001_0110, 12, 21, 1),
    (0b0_0000_0001_1010, 13, 0, 12),
    (0b0_0000_0001_1001, 13, 0, 13),
    (0b0_0000_0001_1000, 13, 0, 14),
    (0b0_0000_0001_0111, 13, 0, 15),
    (0b0_0000_0001_0110, 13, 1, 6),
    (0b0_0000_0001_0101, 13, 1, 7),
    (0b0_0000_0001_0100, 13, 2, 5),
    (0b0_0000_0001_0011, 13, 3, 4),
    (0b0_0000_0001_0010, 13, 5, 3),
    (0b0_0000_0001_0001, 13, 9, 2),
    (0b0_0000_0001_0000, 13, 10, 2),
    (0b0_0000_0001_1111, 13, 22, 1),
    (0b0_0000_0001_1110, 13, 23, 1),
    (0b0_0000_0001_1101, 13, 24, 1),
    (0b0_0000_0001_1100, 13, 25, 1),
    (0b0_0000_0001_1011, 13, 26, 1),
    (0b00_0000_0001_1111, 14, 0, 16),
    (0b00_0000_0001_1110, 14, 0, 17),
    (0b00_0000_0001_1101, 14, 0, 18),
    (0b00_0000_0001_1100, 14, 0, 19),
    (0b00_0000_0001_1011, 14, 0, 20),
    (0b00_0000_0001_1010, 14, 0, 21),
    (0b00_0000_0001_1001, 14, 0, 22),
    (0b00_0000_0001_1000, 14, 0, 23),
    (0b00_0000_0001_0111, 14, 0, 24),
    (0b00_0000_0001_0110, 14, 0, 25),
    (0b00_0000_0001_0101, 14, 0, 26),
    (0b00_0000_0001_0100, 14, 0, 27),
    (0b00_0000_0001_0011, 14, 0, 28),
    (0b00_0000_0001_0010, 14, 0, 29),
    (0b00_0000_0001_0001, 14, 0, 30),
    (0b00_0000_0001_0000, 14, 0, 31),
    (0b000_0000_0001_1000, 15, 0, 32),
    (0b000_0000_0001_0111, 15, 0, 33),
    (0b000_0000_0001_0110, 15, 0, 34),
    (0b000_0000_0001_0101, 15, 0, 35),
    (0b000_0000_0001_0100, 15, 0, 36),
    (0b000_0000_0001_0011, 15, 0, 37),
    (0b000_0000_0001_0010, 15, 0, 38),
    (0b000_0000_0001_0001, 15, 0, 39),
    (0b000_0000_0001_0000, 15, 0, 40),
    (0b000_0000_0001_1111, 15, 1, 8),
    (0b000_0000_0001_1110, 15, 1, 9),
    (0b000_0000_0001_1101, 15, 1, 10),
    (0b000_0000_0001_1100, 15, 1, 11),
    (0b000_0000_0001_1011, 15, 1, 12),
    (0b000_0000_0001_1010, 15, 1, 13),
    (0b000_0000_0001_1001, 15, 1, 14),
    (0b0000_0000_0001_0011, 16, 1, 15),
    (0b0000_0000_0001_0010, 16, 1, 16),
    (0b0000_0000_0001_0001, 16, 1, 17),
    (0b0000_0000_0001_0000, 16, 1, 18),
    (0b0000_0000_0001_0100, 16, 6, 3),
    (0b0000_0000_0001_1010, 16, 11, 2),
    (0b0000_0000_0001_1001, 16, 12, 2),
    (0b0000_0000_0001_1000, 16, 13, 2),
    (0b0000_0000_0001_0111, 16, 14, 2),
    (0b0000_0000_0001_0110, 16, 15, 2),
    (0b0000_0000_0001_0101, 16, 16, 2),
    (0b0000_0000_0001_1111, 16, 27, 1),
    (0b0000_0000_0001_1110, 16, 28, 1),
    (0b0000_0000_0001_1101, 16, 29, 1),
    (0b0000_0000_0001_1100, 16, 30, 1),
    (0b0000_0000_0001_1011, 16, 31, 1),
];

// Independently transcribed from H.262 (02/2000), second edition, Annex B,
// Table B.15. Codes exclude the trailing sign bit.
const ALTERNATE_AC_FIXTURES: &[(u32, u8, u8, i16)] = &[
    (0b10, 2, 0, 1),
    (0b010, 3, 1, 1),
    (0b110, 3, 0, 2),
    (0b0_0101, 5, 2, 1),
    (0b0111, 4, 0, 3),
    (0b0_0111, 5, 3, 1),
    (0b00_0110, 6, 4, 1),
    (0b0_0110, 5, 1, 2),
    (0b00_0111, 6, 5, 1),
    (0b000_0110, 7, 6, 1),
    (0b000_0100, 7, 7, 1),
    (0b1_1100, 5, 0, 4),
    (0b000_0111, 7, 2, 2),
    (0b000_0101, 7, 8, 1),
    (0b111_1000, 7, 9, 1),
    (0b1_1101, 5, 0, 5),
    (0b00_0101, 6, 0, 6),
    (0b111_1001, 7, 1, 3),
    (0b0010_0110, 8, 3, 2),
    (0b111_1010, 7, 10, 1),
    (0b0010_0001, 8, 11, 1),
    (0b0010_0101, 8, 12, 1),
    (0b0010_0100, 8, 13, 1),
    (0b00_0100, 6, 0, 7),
    (0b0010_0111, 8, 1, 4),
    (0b1111_1100, 8, 2, 3),
    (0b1111_1101, 8, 4, 2),
    (0b0_0000_0100, 9, 5, 2),
    (0b0_0000_0101, 9, 14, 1),
    (0b0_0000_0111, 9, 15, 1),
    (0b00_0000_1101, 10, 16, 1),
    (0b111_1011, 7, 0, 8),
    (0b111_1100, 7, 0, 9),
    (0b0010_0011, 8, 0, 10),
    (0b0010_0010, 8, 0, 11),
    (0b0010_0000, 8, 1, 5),
    (0b00_0000_1100, 10, 2, 4),
    (0b0000_0001_1100, 12, 3, 3),
    (0b0000_0001_0010, 12, 4, 3),
    (0b0000_0001_1110, 12, 6, 2),
    (0b0000_0001_0101, 12, 7, 2),
    (0b0000_0001_0001, 12, 8, 2),
    (0b0000_0001_1111, 12, 17, 1),
    (0b0000_0001_1010, 12, 18, 1),
    (0b0000_0001_1001, 12, 19, 1),
    (0b0000_0001_0111, 12, 20, 1),
    (0b0000_0001_0110, 12, 21, 1),
    (0b1111_1010, 8, 0, 12),
    (0b1111_1011, 8, 0, 13),
    (0b1111_1110, 8, 0, 14),
    (0b1111_1111, 8, 0, 15),
    (0b0_0000_0001_0110, 13, 1, 6),
    (0b0_0000_0001_0101, 13, 1, 7),
    (0b0_0000_0001_0100, 13, 2, 5),
    (0b0_0000_0001_0011, 13, 3, 4),
    (0b0_0000_0001_0010, 13, 5, 3),
    (0b0_0000_0001_0001, 13, 9, 2),
    (0b0_0000_0001_0000, 13, 10, 2),
    (0b0_0000_0001_1111, 13, 22, 1),
    (0b0_0000_0001_1110, 13, 23, 1),
    (0b0_0000_0001_1101, 13, 24, 1),
    (0b0_0000_0001_1100, 13, 25, 1),
    (0b0_0000_0001_1011, 13, 26, 1),
    (0b00_0000_0001_1111, 14, 0, 16),
    (0b00_0000_0001_1110, 14, 0, 17),
    (0b00_0000_0001_1101, 14, 0, 18),
    (0b00_0000_0001_1100, 14, 0, 19),
    (0b00_0000_0001_1011, 14, 0, 20),
    (0b00_0000_0001_1010, 14, 0, 21),
    (0b00_0000_0001_1001, 14, 0, 22),
    (0b00_0000_0001_1000, 14, 0, 23),
    (0b00_0000_0001_0111, 14, 0, 24),
    (0b00_0000_0001_0110, 14, 0, 25),
    (0b00_0000_0001_0101, 14, 0, 26),
    (0b00_0000_0001_0100, 14, 0, 27),
    (0b00_0000_0001_0011, 14, 0, 28),
    (0b00_0000_0001_0010, 14, 0, 29),
    (0b00_0000_0001_0001, 14, 0, 30),
    (0b00_0000_0001_0000, 14, 0, 31),
    (0b000_0000_0001_1000, 15, 0, 32),
    (0b000_0000_0001_0111, 15, 0, 33),
    (0b000_0000_0001_0110, 15, 0, 34),
    (0b000_0000_0001_0101, 15, 0, 35),
    (0b000_0000_0001_0100, 15, 0, 36),
    (0b000_0000_0001_0011, 15, 0, 37),
    (0b000_0000_0001_0010, 15, 0, 38),
    (0b000_0000_0001_0001, 15, 0, 39),
    (0b000_0000_0001_0000, 15, 0, 40),
    (0b000_0000_0001_1111, 15, 1, 8),
    (0b000_0000_0001_1110, 15, 1, 9),
    (0b000_0000_0001_1101, 15, 1, 10),
    (0b000_0000_0001_1100, 15, 1, 11),
    (0b000_0000_0001_1011, 15, 1, 12),
    (0b000_0000_0001_1010, 15, 1, 13),
    (0b000_0000_0001_1001, 15, 1, 14),
    (0b0000_0000_0001_0011, 16, 1, 15),
    (0b0000_0000_0001_0010, 16, 1, 16),
    (0b0000_0000_0001_0001, 16, 1, 17),
    (0b0000_0000_0001_0000, 16, 1, 18),
    (0b0000_0000_0001_0100, 16, 6, 3),
    (0b0000_0000_0001_1010, 16, 11, 2),
    (0b0000_0000_0001_1001, 16, 12, 2),
    (0b0000_0000_0001_1000, 16, 13, 2),
    (0b0000_0000_0001_0111, 16, 14, 2),
    (0b0000_0000_0001_0110, 16, 15, 2),
    (0b0000_0000_0001_0101, 16, 16, 2),
    (0b0000_0000_0001_1111, 16, 27, 1),
    (0b0000_0000_0001_1110, 16, 28, 1),
    (0b0000_0000_0001_1101, 16, 29, 1),
    (0b0000_0000_0001_1100, 16, 30, 1),
    (0b0000_0000_0001_1011, 16, 31, 1),
];

// Independently transcribed from H.262 (02/2000), Figure 7-2.
const ZIGZAG_TO_RASTER_FIXTURE: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

// Independently transcribed in the raster-indexed representation printed by
// H.262 (02/2000), second edition, Figure 7-3: scan[1][v][u].
const ALTERNATE_SCAN_AT_RASTER_FIXTURE: [usize; 64] = [
    0, 4, 6, 20, 22, 36, 38, 52, 1, 5, 7, 21, 23, 37, 39, 53, 2, 8, 19, 24, 34, 40, 50, 54, 3, 9,
    18, 25, 35, 41, 51, 55, 10, 17, 26, 30, 42, 46, 56, 60, 11, 16, 27, 31, 43, 47, 57, 61, 12, 15,
    28, 32, 44, 48, 58, 62, 13, 14, 29, 33, 45, 49, 59, 63,
];

#[test]
fn matches_every_independently_transcribed_normal_ac_code_and_sign() {
    assert_eq!(NORMAL_AC_FIXTURES.len(), 111);
    for &(code, code_len, run, level) in NORMAL_AC_FIXTURES {
        for sign in [0_u32, 1] {
            let mut bits = FixtureBits::default();
            bits.push(0b100, 3); // Luma DC size 0.
            bits.push(code, code_len);
            bits.push(sign, 1);
            bits.push(0b10, 2); // End of block.
            let payload = bits.finish_padded();
            let mut predictors = [128; 3];
            let block = decode_intra_block(
                direct_unit(&payload),
                0,
                IntraDcComponent::Luma,
                &mut predictors,
            )
            .expect("independent normal AC fixture must decode");

            let scan_index = 1 + usize::from(run);
            let raster_index = ZIGZAG_TO_RASTER_FIXTURE[scan_index];
            let expected_level = if sign == 0 { level } else { -level };
            assert_eq!(block.coefficients[0], 128);
            assert_eq!(block.coefficients[raster_index], expected_level);
            assert_eq!(block.non_zero_count, 2);
            assert_eq!(block.next_bit_offset, 3 + usize::from(code_len) + 1 + 2);
            assert!(
                block
                    .coefficients
                    .iter()
                    .enumerate()
                    .all(|(index, &value)| index == 0 || index == raster_index || value == 0)
            );
        }
    }
}

#[test]
fn matches_every_independently_transcribed_alternate_ac_code_and_sign() {
    assert_eq!(ALTERNATE_AC_FIXTURES.len(), 111);
    let options = PictureBlockCodingOptions {
        vlc_format: IntraVlcFormat::Alternate,
        ..PictureBlockCodingOptions::DEFAULT
    };
    for &(code, code_len, run, level) in ALTERNATE_AC_FIXTURES {
        for sign in [0_u32, 1] {
            let mut bits = FixtureBits::default();
            bits.push(0b100, 3); // Luma DC size 0.
            bits.push(code, code_len);
            bits.push(sign, 1);
            bits.push(0b0110, 4); // Table B.15 end of block.
            let payload = bits.finish_padded();
            let mut predictors = [128; 3];
            let block = decode_intra_block_with_options(
                direct_unit(&payload),
                0,
                IntraDcComponent::Luma,
                &mut predictors,
                options,
            )
            .expect("independent alternate AC fixture must decode");

            let scan_index = 1 + usize::from(run);
            let raster_index = ZIGZAG_TO_RASTER_FIXTURE[scan_index];
            let expected_level = if sign == 0 { level } else { -level };
            assert_eq!(block.coefficients[0], 128);
            assert_eq!(block.coefficients[raster_index], expected_level);
            assert_eq!(block.non_zero_count, 2);
            assert_eq!(block.next_bit_offset, 3 + usize::from(code_len) + 1 + 4);
            assert!(
                block
                    .coefficients
                    .iter()
                    .enumerate()
                    .all(|(index, &value)| index == 0 || index == raster_index || value == 0)
            );
        }
    }
}

#[test]
fn applies_every_entry_of_both_inverse_scan_patterns() {
    for scan in [CoefficientScan::ZigZag, CoefficientScan::Alternate] {
        let options = PictureBlockCodingOptions {
            scan,
            ..PictureBlockCodingOptions::DEFAULT
        };
        for scan_index in 1_u8..64 {
            let mut bits = FixtureBits::default();
            bits.push(0b100, 3); // Luma DC size 0.
            bits.push(0b00_0001, 6); // Table B.14 Escape.
            bits.push(u32::from(scan_index - 1), 6);
            bits.push(u32::from(scan_index), 12);
            bits.push(0b10, 2); // Table B.14 end of block.
            let payload = bits.finish_padded();
            let mut predictors = [128; 3];
            let block = decode_intra_block_with_options(
                direct_unit(&payload),
                0,
                IntraDcComponent::Luma,
                &mut predictors,
                options,
            )
            .expect("independent inverse-scan fixture must decode");

            let raster_index = match scan {
                CoefficientScan::ZigZag => ZIGZAG_TO_RASTER_FIXTURE[usize::from(scan_index)],
                CoefficientScan::Alternate => ALTERNATE_SCAN_AT_RASTER_FIXTURE
                    .iter()
                    .position(|&entry| entry == usize::from(scan_index))
                    .expect("Figure 7-3 scan indexes form a permutation"),
            };
            assert_eq!(block.coefficients[0], 128);
            assert_eq!(block.coefficients[raster_index], i16::from(scan_index));
            assert_eq!(block.non_zero_count, 2);
            assert!(
                block
                    .coefficients
                    .iter()
                    .enumerate()
                    .all(|(index, &value)| index == 0 || index == raster_index || value == 0)
            );
        }
    }
}

#[test]
fn alternate_vlc_truncations_are_positional_and_transactional() {
    let options = PictureBlockCodingOptions {
        vlc_format: IntraVlcFormat::Alternate,
        ..PictureBlockCodingOptions::DEFAULT
    };
    let fixtures = [
        // Three leading bits + DC + Table B.15 (0, 1), missing its sign.
        (3, vec![0b0001_0010], StreamPosition::byte(101), 1, 0),
        // Seven leading bits + DC + Escape, missing its six-bit run.
        (7, vec![0, 0b0100_0001], StreamPosition::byte(102), 6, 0),
        // Two leading bits + DC + one coefficient, missing the next VLC.
        (2, vec![0b0010_0100], StreamPosition::byte(101), 2, 0),
    ];

    for (bit_offset, payload, position, needed_bits, remaining_bits) in fixtures {
        let mut predictors = [128; 3];
        assert_eq!(
            decode_intra_block_with_options(
                direct_unit(&payload),
                bit_offset,
                IntraDcComponent::Luma,
                &mut predictors,
                options,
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
fn rejects_invalid_alternate_ac_vlc_and_rolls_back_the_dc_predictor() {
    let mut bits = FixtureBits::default();
    bits.push(0b001, 3); // Luma DC +1.
    bits.push(0, 16); // No Table B.15 code has this prefix.
    let payload = bits.finish_padded();
    let mut predictors = [128; 3];
    assert_eq!(
        decode_intra_block_with_options(
            direct_unit(&payload),
            0,
            IntraDcComponent::Luma,
            &mut predictors,
            PictureBlockCodingOptions {
                vlc_format: IntraVlcFormat::Alternate,
                ..PictureBlockCodingOptions::DEFAULT
            },
        ),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 100,
                bit_offset: 3,
            },
            context: SyntaxContext::Block,
            kind: MalformedKind::InvalidVlc {
                field: SyntaxField::DctCoefficient,
                examined_bits: 16,
            },
        }))
    );
    assert_eq!(predictors, [128; 3]);
}

#[test]
fn decodes_empty_ac_and_mixed_normal_escape_coefficients() {
    let mut empty = FixtureBits::default();
    empty.push(0b100, 3);
    empty.push(0b10, 2);
    let empty_payload = empty.finish_padded();
    let mut predictors = [128; 3];
    let block = decode_intra_block(
        direct_unit(&empty_payload),
        0,
        IntraDcComponent::Luma,
        &mut predictors,
    )
    .expect("DC followed by EOB is a valid intra block");
    assert_eq!(block.coefficients[0], 128);
    assert_eq!(block.non_zero_count, 1);
    assert_eq!(block.next_bit_offset, 5);

    let mut mixed = FixtureBits::default();
    mixed.push(0b100, 3); // DC 128.
    mixed.push(0b0100, 4); // Run 0, level 2.
    mixed.push(0, 1);
    mixed.push(0b0101, 4); // Run 2, level 1.
    mixed.push(1, 1);
    mixed.push(0b00_0001, 6); // Escape.
    mixed.push(3, 6);
    mixed.push(0x801, 12); // -2047.
    mixed.push(0b10, 2);
    let mixed_payload = mixed.finish_padded();
    let block = decode_intra_block(
        direct_unit(&mixed_payload),
        0,
        IntraDcComponent::Luma,
        &mut predictors,
    )
    .expect("mixed normal and escape syntax must decode");
    assert_eq!(block.coefficients[0], 128);
    assert_eq!(block.coefficients[1], 2); // Scan index 1.
    assert_eq!(block.coefficients[9], -1); // Scan index 4.
    assert_eq!(block.coefficients[17], -2047); // Scan index 8.
    assert_eq!(block.non_zero_count, 4);
}

#[test]
fn decodes_mpeg2_escape_level_boundaries() {
    for (raw_level, expected) in [
        (0x001_u32, 1_i16),
        (0x7ff, 2047),
        (0x801, -2047),
        (0xfff, -1),
    ] {
        let mut bits = FixtureBits::default();
        bits.push(0b100, 3);
        bits.push(0b00_0001, 6);
        bits.push(2, 6);
        bits.push(raw_level, 12);
        bits.push(0b10, 2);
        let payload = bits.finish_padded();
        let mut predictors = [128; 3];
        let block = decode_intra_block(
            direct_unit(&payload),
            0,
            IntraDcComponent::Luma,
            &mut predictors,
        )
        .expect("legal escape boundary must decode");
        assert_eq!(block.coefficients[16], expected); // Scan index 3.
    }
}

#[test]
fn reports_each_ac_truncation_at_the_syntax_element_start() {
    let fixtures = [
        // DC + five-bit prefix of a longer AC VLC.
        (
            0,
            vec![0b0010_0000],
            StreamPosition {
                byte_offset: 100,
                bit_offset: 3,
            },
            6,
            5,
        ),
        // Three leading bits + DC + run/level VLC, missing its sign.
        (3, vec![0b0000_0111], StreamPosition::byte(101), 1, 0),
        // Seven leading bits + DC + Escape, missing its six-bit run.
        (7, vec![0, 0b0100_0001], StreamPosition::byte(102), 6, 0),
        // One leading bit + DC + Escape + run, missing its level.
        (
            1,
            vec![0b0001_0000, 0b0100_0000],
            StreamPosition::byte(102),
            12,
            0,
        ),
        // Two leading bits + DC + one coefficient, missing EOB.
        (2, vec![0b0000_1110], StreamPosition::byte(101), 2, 0),
    ];

    for (bit_offset, payload, position, needed_bits, remaining_bits) in fixtures {
        let mut predictors = [128; 3];
        assert_eq!(
            decode_intra_block(
                direct_unit(&payload),
                bit_offset,
                IntraDcComponent::Luma,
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
fn rejects_invalid_ac_vlc_and_rolls_back_the_dc_predictor() {
    let mut bits = FixtureBits::default();
    bits.push(0b001, 3); // Luma DC +1.
    bits.push(0, 16); // No Table B.14 code has this prefix.
    let payload = bits.finish_padded();
    let mut predictors = [128; 3];
    assert_eq!(
        decode_intra_block(
            direct_unit(&payload),
            0,
            IntraDcComponent::Luma,
            &mut predictors,
        ),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 100,
                bit_offset: 3,
            },
            context: SyntaxContext::Block,
            kind: MalformedKind::InvalidVlc {
                field: SyntaxField::DctCoefficient,
                examined_bits: 16,
            },
        }))
    );
    assert_eq!(predictors, [128; 3]);
}

#[test]
fn rejects_forbidden_and_reserved_escape_levels_at_their_positions() {
    for (raw_level, kind) in [
        (
            0_u32,
            MalformedKind::ZeroValue {
                field: SyntaxField::DctEscapeLevel,
            },
        ),
        (
            0x800,
            MalformedKind::ReservedValue {
                field: SyntaxField::DctEscapeLevel,
                value: 0x800,
            },
        ),
    ] {
        let mut bits = FixtureBits::default();
        bits.push(0b001, 3); // Luma DC +1.
        bits.push(0b00_0001, 6);
        bits.push(0, 6);
        bits.push(raw_level, 12);
        let payload = bits.finish_padded();
        let mut predictors = [128; 3];
        assert_eq!(
            decode_intra_block(
                direct_unit(&payload),
                0,
                IntraDcComponent::Luma,
                &mut predictors,
            ),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition {
                    byte_offset: 101,
                    bit_offset: 7,
                },
                context: SyntaxContext::Block,
                kind,
            }))
        );
        assert_eq!(predictors, [128; 3]);
    }
}

#[test]
fn rejects_a_run_beyond_coefficient_63_transactionally() {
    let mut bits = FixtureBits::default();
    bits.push(0b001, 3); // Luma DC +1.
    bits.push(0b00_0001, 6);
    bits.push(63, 6);
    bits.push(1, 12);
    bits.push(0b10, 2);
    let payload = bits.finish_padded();
    let mut predictors = [128; 3];
    assert_eq!(
        decode_intra_block(
            direct_unit(&payload),
            0,
            IntraDcComponent::Luma,
            &mut predictors,
        ),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 100,
                bit_offset: 3,
            },
            context: SyntaxContext::Block,
            kind: MalformedKind::ValueOutOfRange {
                field: SyntaxField::DctCoefficientIndex,
                minimum: 1,
                maximum: 63,
                actual: 64,
            },
        }))
    );
    assert_eq!(predictors, [128; 3]);
}
