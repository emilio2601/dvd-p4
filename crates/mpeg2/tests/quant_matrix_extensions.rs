use dvd_p4_mpeg2::{
    DecodeError, IncompleteError, MalformedError, MalformedKind, NonIntraQuantizerMatrix,
    QuantizerMatrixUpdates, StartCode, StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField,
    UnsupportedError, UnsupportedKind, parse_quant_matrix_extension,
    validate_quant_matrix_extension_subset,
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
            code: 0xb5,
            payload_offset: 100,
        },
        payload,
    }
}

fn extension_payload(
    intra: Option<[u8; 64]>,
    non_intra: Option<[u8; 64]>,
    chroma_intra: Option<[u8; 64]>,
    chroma_non_intra: Option<[u8; 64]>,
) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(3, 4);
    for matrix in [intra, non_intra, chroma_intra, chroma_non_intra] {
        bits.push(u32::from(matrix.is_some()), 1);
        if let Some(values) = matrix {
            for value in values {
                bits.push(u32::from(value), 8);
            }
        }
    }
    bits.finish_padded()
}

fn ordered_intra_matrix() -> [u8; 64] {
    let mut matrix = [0_u8; 64];
    matrix[0] = 8;
    for (index, value) in matrix.iter_mut().enumerate().skip(1) {
        *value = u8::try_from(index).expect("matrix index fits one byte");
    }
    matrix
}

#[test]
fn parses_validates_and_inverse_scans_a_common_intra_update() {
    let payload = extension_payload(Some(ordered_intra_matrix()), None, None, None);
    let extension = parse_quant_matrix_extension(direct_unit(&payload))
        .expect("independent matrix extension is complete");
    assert_eq!(extension.position, StreamPosition::byte(100));
    assert_eq!(
        extension
            .intra_quantizer_matrix
            .expect("fixture carries an intra update"),
        ordered_intra_matrix()
    );
    assert!(extension.non_intra_quantizer_matrix.is_none());
    assert!(extension.chroma_intra_quantizer_matrix.is_none());
    assert!(extension.chroma_non_intra_quantizer_matrix.is_none());

    let matrix = validate_quant_matrix_extension_subset(&extension)
        .expect("common 4:2:0 intra update is supported")
        .intra
        .expect("fixture replaces the intra matrix");
    let expected_raster = [
        8, 1, 5, 6, 14, 15, 27, 28, 2, 4, 7, 13, 16, 26, 29, 42, 3, 8, 12, 17, 25, 30, 41, 43, 9,
        11, 18, 24, 31, 40, 44, 53, 10, 19, 23, 32, 39, 45, 52, 54, 20, 22, 33, 38, 46, 51, 55, 60,
        21, 34, 37, 47, 50, 56, 59, 61, 35, 36, 48, 49, 57, 58, 62, 63,
    ];
    assert_eq!(matrix.raster_order(), &expected_raster);
}

#[test]
fn accepts_an_extension_with_no_matrix_updates() {
    let payload = extension_payload(None, None, None, None);
    let extension = parse_quant_matrix_extension(direct_unit(&payload))
        .expect("four cleared load flags are valid syntax");
    assert_eq!(
        validate_quant_matrix_extension_subset(&extension),
        Ok(QuantizerMatrixUpdates {
            intra: None,
            non_intra: None,
        })
    );
}

#[test]
fn every_truncation_during_an_intra_download_is_incomplete() {
    let payload = extension_payload(Some(ordered_intra_matrix()), None, None, None);
    for length in 0..payload.len() {
        assert!(
            matches!(
                parse_quant_matrix_extension(direct_unit(&payload[..length])),
                Err(DecodeError::Incomplete(IncompleteError { .. }))
            ),
            "payload byte {length} must not complete the matrix"
        );
    }
}

#[test]
fn rejects_forbidden_intra_weights_at_their_transmitted_positions() {
    let mut reserved_dc = ordered_intra_matrix();
    reserved_dc[0] = 9;
    let payload = extension_payload(Some(reserved_dc), None, None, None);
    let extension = parse_quant_matrix_extension(direct_unit(&payload)).expect("complete syntax");
    assert_eq!(
        validate_quant_matrix_extension_subset(&extension),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 100,
                bit_offset: 5,
            },
            context: SyntaxContext::QuantMatrixExtension,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::QuantizerMatrix,
                value: 9,
            },
        }))
    );

    let mut zero = ordered_intra_matrix();
    zero[11] = 0;
    let payload = extension_payload(Some(zero), None, None, None);
    let extension = parse_quant_matrix_extension(direct_unit(&payload)).expect("complete syntax");
    assert_eq!(
        validate_quant_matrix_extension_subset(&extension),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 111,
                bit_offset: 5,
            },
            context: SyntaxContext::QuantMatrixExtension,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::QuantizerMatrix,
            },
        }))
    );
}

#[test]
fn accepts_and_retains_valid_non_intra_updates() {
    let payload = extension_payload(None, Some([16; 64]), None, None);
    let extension = parse_quant_matrix_extension(direct_unit(&payload)).expect("complete syntax");
    assert_eq!(
        validate_quant_matrix_extension_subset(&extension),
        Ok(QuantizerMatrixUpdates {
            intra: None,
            non_intra: Some(NonIntraQuantizerMatrix::DEFAULT),
        })
    );

    let mut zero = [16_u8; 64];
    zero[3] = 0;
    let payload = extension_payload(None, Some(zero), None, None);
    let extension = parse_quant_matrix_extension(direct_unit(&payload)).expect("complete syntax");
    assert_eq!(
        validate_quant_matrix_extension_subset(&extension),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 103,
                bit_offset: 6,
            },
            context: SyntaxContext::QuantMatrixExtension,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::QuantizerMatrix,
            },
        }))
    );
}

#[test]
fn rejects_separate_chroma_flags_for_the_accepted_420_sequence() {
    let payload = extension_payload(None, None, Some(ordered_intra_matrix()), None);
    let extension = parse_quant_matrix_extension(direct_unit(&payload)).expect("complete syntax");
    assert_eq!(
        validate_quant_matrix_extension_subset(&extension),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 100,
                bit_offset: 6,
            },
            context: SyntaxContext::QuantMatrixExtension,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::QuantizerMatrix,
                expected: 0,
                actual: 1,
            },
        }))
    );

    let payload = extension_payload(None, None, None, Some([16; 64]));
    let extension = parse_quant_matrix_extension(direct_unit(&payload)).expect("complete syntax");
    assert_eq!(
        validate_quant_matrix_extension_subset(&extension),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 100,
                bit_offset: 7,
            },
            context: SyntaxContext::QuantMatrixExtension,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::QuantizerMatrix,
                expected: 0,
                actual: 1,
            },
        }))
    );
}

#[test]
fn classifies_another_extension_identifier() {
    let payload = [0x20];
    assert_eq!(
        parse_quant_matrix_extension(direct_unit(&payload)),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition::byte(100),
            context: SyntaxContext::QuantMatrixExtension,
            kind: UnsupportedKind::Extension { identifier: 2 },
        }))
    );
}
