use crate::literals as syntax;
use crate::support;
use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, MalformedKind, NonIntraQuantizerMatrix, QuantizerMatrixUpdates,
    SyntaxContext, SyntaxField, UnsupportedKind, parse_quant_matrix_extension,
    parse_sequence_extension, parse_sequence_header, validate_quant_matrix_extension_subset,
    validate_sequence_subset,
};
use support::{direct_unit, fixture_bits::FixtureBits};
use syntax::*;

// Two syntax locations load the same normative matrices. Validate each loader
// against the same independent values, without duplicating the numerical oracle.
fn payload(extension: bool, matrices: &[Option<[u8; 64]>; 4]) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    if extension {
        bits.push(3, 4);
    } else {
        for (value, width) in [
            (720, 12),
            (576, 12),
            (3, 4),
            (3, 4),
            (15_000, 18),
            (1, 1),
            (112, 10),
            (0, 1),
        ] {
            bits.push_checked(value, width);
        }
    }
    for matrix in &matrices[..if extension { 4 } else { 2 }] {
        bits.push(u32::from(matrix.is_some()), 1);
        if let Some(values) = matrix {
            for value in values {
                bits.push(u32::from(*value), 8);
            }
        }
    }
    bits.finish_padded()
}

fn parse(extension: bool, payload: &[u8]) -> Result<QuantizerMatrixUpdates, DecodeError> {
    if extension {
        let parsed = parse_quant_matrix_extension(direct_unit(0xb5, 100, payload))?;
        validate_quant_matrix_extension_subset(&parsed)
    } else {
        let header = parse_sequence_header(direct_unit(0xb3, 100, payload))?;
        let bytes = support::fixture_bytes(include_str!(
            "../../../../testdata/generated/streams/header-trace-progressive-intra.hex"
        ));
        let extension = parse_sequence_extension(direct_unit(0xb5, 16, &bytes[16..22])).unwrap();
        let parameters = validate_sequence_subset(&header, &extension, DecodeLimits::default())?;
        Ok(QuantizerMatrixUpdates {
            intra: header
                .intra_quantizer_matrix
                .map(|_| parameters.intra_quantizer_matrix),
            non_intra: header
                .non_intra_quantizer_matrix
                .map(|_| parameters.non_intra_quantizer_matrix),
        })
    }
}

#[test]
fn both_loaders_retain_matrices_and_inverse_scan_independent_values() {
    for extension in [false, true] {
        for non_intra in [None, Some([16; 64])] {
            for intra in [None, Some(ordered_intra_matrix())] {
                let updates = parse(
                    extension,
                    &payload(extension, &[intra, non_intra, None, None]),
                )
                .unwrap();
                assert_eq!(
                    updates.intra.map(|m| *m.raster_order()),
                    intra.map(|_| ORDERED_INTRA_RASTER)
                );
                assert_eq!(
                    updates.non_intra,
                    non_intra.map(|_| NonIntraQuantizerMatrix::DEFAULT)
                );
            }
        }
        let bytes = payload(extension, &[Some(ordered_intra_matrix()), None, None, None]);
        for length in 0..bytes.len() {
            assert!(
                matches!(
                    parse(extension, &bytes[..length]),
                    Err(DecodeError::Incomplete(_))
                ),
                "extension {extension}, length {length}"
            );
        }
    }
}

#[test]
fn both_loaders_reject_forbidden_weights_at_transmitted_positions() {
    for extension in [false, true] {
        let context = if extension {
            SyntaxContext::QuantMatrixExtension
        } else {
            SyntaxContext::SequenceSubset
        };
        for (intra, index, value, kind) in [
            (
                true,
                0,
                0,
                MalformedKind::ZeroValue {
                    field: SyntaxField::QuantizerMatrix,
                },
            ),
            (
                true,
                11,
                0,
                MalformedKind::ZeroValue {
                    field: SyntaxField::QuantizerMatrix,
                },
            ),
            (
                false,
                3,
                0,
                MalformedKind::ZeroValue {
                    field: SyntaxField::QuantizerMatrix,
                },
            ),
        ] {
            let mut matrix = if intra {
                ordered_intra_matrix()
            } else {
                [16; 64]
            };
            matrix[index] = value;
            let matrices = if intra {
                [Some(matrix), None, None, None]
            } else {
                [None, Some(matrix), None, None]
            };
            // Header/extension first weight bits are 63/5; skipping an unloaded
            // intra flag moves the first non-intra weight one bit further.
            let first_bit = if extension { 5 } else { 63 };
            let bit = first_bit + usize::from(!intra) + 8 * index;
            let position = dvd_p4_mpeg2::StreamPosition::from_relative_bits(100, bit);
            assert_eq!(
                parse(extension, &payload(extension, &matrices)),
                Err(malformed(position, context, kind))
            );
        }
    }
}

#[test]
fn both_loaders_normalize_the_unused_intra_dc_weight() {
    let mut matrix = ordered_intra_matrix();
    matrix[0] = 4;
    for extension in [false, true] {
        let updates = parse(
            extension,
            &payload(extension, &[Some(matrix), None, None, None]),
        )
        .unwrap();
        assert_eq!(updates.intra.unwrap().raster_order(), &ORDERED_INTRA_RASTER);
    }
}

#[test]
fn rejects_separate_chroma_flags_for_420_and_other_extension_identifiers() {
    for (index, bit) in [(2, 6), (3, 7)] {
        let mut matrices = [None; 4];
        matrices[index] = Some(if index == 2 {
            ordered_intra_matrix()
        } else {
            [16; 64]
        });
        assert_eq!(
            parse(true, &payload(true, &matrices)),
            Err(malformed(
                pos(100, bit),
                SyntaxContext::QuantMatrixExtension,
                MalformedKind::ExpectedValue {
                    field: SyntaxField::QuantizerMatrix,
                    expected: 0,
                    actual: 1
                }
            ))
        );
    }
    assert_eq!(
        parse(true, &[0x20]),
        Err(unsupported(
            pos(100, 0),
            SyntaxContext::QuantMatrixExtension,
            UnsupportedKind::Extension { identifier: 2 }
        ))
    );
}
