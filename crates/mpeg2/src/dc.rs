//! Intra-block DC decoding from ITU-T H.262 (02/2000), clauses
//! 6.2.6, 6.3.18, and 7.2.1, Tables 7-1–7-2, and Annex B Tables B.12–B.13.

use crate::{
    BitReader, BitReaderError, DecodeError, IncompleteError, IntraDcPrecision, MalformedError,
    MalformedKind, StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField, VlcEntry,
    VlcReadError, VlcTable,
};

const LUMA_DC_SIZE_CODES: &[VlcEntry<u8>] = &[
    VlcEntry::new(0b100, 3, 0),
    VlcEntry::new(0b00, 2, 1),
    VlcEntry::new(0b01, 2, 2),
    VlcEntry::new(0b101, 3, 3),
    VlcEntry::new(0b110, 3, 4),
    VlcEntry::new(0b1110, 4, 5),
    VlcEntry::new(0b1_1110, 5, 6),
    VlcEntry::new(0b11_1110, 6, 7),
    VlcEntry::new(0b111_1110, 7, 8),
    VlcEntry::new(0b1111_1110, 8, 9),
    VlcEntry::new(0b1_1111_1110, 9, 10),
    VlcEntry::new(0b1_1111_1111, 9, 11),
];

const CHROMA_DC_SIZE_CODES: &[VlcEntry<u8>] = &[
    VlcEntry::new(0b00, 2, 0),
    VlcEntry::new(0b01, 2, 1),
    VlcEntry::new(0b10, 2, 2),
    VlcEntry::new(0b110, 3, 3),
    VlcEntry::new(0b1110, 4, 4),
    VlcEntry::new(0b1_1110, 5, 5),
    VlcEntry::new(0b11_1110, 6, 6),
    VlcEntry::new(0b111_1110, 7, 7),
    VlcEntry::new(0b1111_1110, 8, 8),
    VlcEntry::new(0b1_1111_1110, 9, 9),
    VlcEntry::new(0b11_1111_1110, 10, 10),
    VlcEntry::new(0b11_1111_1111, 10, 11),
];

/// Colour component selecting an intra DC-size table and predictor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntraDcComponent {
    /// Luminance, used by 4:2:0 block indices 0 through 3.
    Luma,
    /// Blue-difference chrominance, used by 4:2:0 block index 4.
    Cb,
    /// Red-difference chrominance, used by 4:2:0 block index 5.
    Cr,
}

impl IntraDcComponent {
    const fn predictor_index(self) -> usize {
        match self {
            Self::Luma => 0,
            Self::Cb => 1,
            Self::Cr => 2,
        }
    }

    const fn size_field(self) -> SyntaxField {
        match self {
            Self::Luma => SyntaxField::DctDcSizeLuminance,
            Self::Cb | Self::Cr => SyntaxField::DctDcSizeChrominance,
        }
    }

    const fn size_codes(self) -> &'static [VlcEntry<u8>] {
        match self {
            Self::Luma => LUMA_DC_SIZE_CODES,
            Self::Cb | Self::Cr => CHROMA_DC_SIZE_CODES,
        }
    }
}

/// Decoded DC syntax for one intra block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntraDcCoefficient {
    /// Absolute position of the DC-size VLC.
    pub position: StreamPosition,
    /// Colour component whose predictor was used.
    pub component: IntraDcComponent,
    /// Number of fixed-length differential bits following the VLC.
    pub size: u8,
    /// Signed differential recovered from those bits.
    pub differential: i16,
    /// Reconstructed coefficient and new predictor value.
    pub value: i16,
    /// Payload-relative bit position immediately after the DC differential.
    pub next_bit_offset: usize,
}

/// Decodes one intra block's DC-size VLC and signed differential.
///
/// `bit_offset` identifies the DC-size VLC within `unit.payload`. Only the
/// predictor selected by `component` is updated. Predictor mutation is
/// transactional: every error leaves all three predictors unchanged.
///
/// This compatibility entry point uses eight-bit intra DC precision. See
/// [`decode_intra_dc_block_with_precision`] for picture-signalled precision.
/// It stops before the block's AC coefficient syntax.
///
/// # Errors
///
/// Returns a positional incomplete error when either the VLC or its fixed-width
/// differential is truncated. Returns a positional malformed error when the
/// reconstructed coefficient is outside the 8-bit range.
pub fn decode_intra_dc_block(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    component: IntraDcComponent,
    predictors: &mut [i16; 3],
) -> Result<IntraDcCoefficient, DecodeError> {
    decode_intra_dc_block_with_precision(
        unit,
        bit_offset,
        component,
        predictors,
        IntraDcPrecision::EightBit,
    )
}

/// Decodes one intra block's DC-size VLC at the selected precision.
///
/// `bit_offset` identifies the DC-size VLC within `unit.payload`. Only the
/// predictor selected by `component` is updated. Predictor mutation is
/// transactional: every error leaves all three predictors unchanged. Callers
/// reset predictors to [`intra_dc_predictor_reset_value`] at slice starts and
/// other predictor-reset points specified by H.262 clause 7.2.1.
///
/// The reconstructed coefficient range is zero through 2^(8 +
/// `intra_dc_precision`) - 1, inclusive. The function stops before the block's
/// AC coefficient syntax.
///
/// # Errors
///
/// Returns a positional incomplete error when either the VLC or its fixed-width
/// differential is truncated. Returns a positional malformed error when the
/// reconstructed coefficient is outside the selected precision's range.
pub fn decode_intra_dc_block_with_precision(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    component: IntraDcComponent,
    predictors: &mut [i16; 3],
    precision: IntraDcPrecision,
) -> Result<IntraDcCoefficient, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_dc(&mut reader, bit_offset, base_offset)?;

    let relative_position = reader.position();
    let position = StreamPosition::from_relative_bits(base_offset, relative_position);
    let size = read_dc_size(&mut reader, base_offset, component)?;
    let differential = read_dc_differential(&mut reader, base_offset, size)?;
    let predictor_index = component.predictor_index();
    let coefficient = i32::from(predictors[predictor_index]) + i32::from(differential);
    let maximum = intra_dc_coefficient_maximum(precision);
    if !(0..=i32::from(maximum)).contains(&coefficient) {
        return Err(MalformedError {
            position,
            context: SyntaxContext::Block,
            kind: MalformedKind::SignedValueOutOfRange {
                field: SyntaxField::IntraDcCoefficient,
                minimum: 0,
                maximum: i32::from(maximum),
                actual: coefficient,
            },
        }
        .into());
    }
    let value = i16::try_from(coefficient).unwrap_or_default();

    predictors[predictor_index] = value;
    Ok(IntraDcCoefficient {
        position,
        component,
        size,
        differential,
        value,
        next_bit_offset: reader.position(),
    })
}

/// Predictor reset value for the selected intra DC precision.
///
/// ITU-T H.262 (02/2000), second edition, clause 7.2.1 specifies 2^(7 +
/// `intra_dc_precision`).
#[must_use]
pub const fn intra_dc_predictor_reset_value(precision: IntraDcPrecision) -> i16 {
    128_i16 << precision.syntax_value()
}

const fn intra_dc_coefficient_maximum(precision: IntraDcPrecision) -> i16 {
    (256_i16 << precision.syntax_value()) - 1
}

fn read_dc_size(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    component: IntraDcComponent,
) -> Result<u8, DecodeError> {
    let table = VlcTable::new(component.size_codes()).map_err(|_| MalformedError {
        position: StreamPosition::from_relative_bits(base_offset, reader.position()),
        context: SyntaxContext::Block,
        kind: MalformedKind::InvalidVlc {
            field: component.size_field(),
            examined_bits: 0,
        },
    })?;
    table.read(reader).map_err(|error| match error {
        VlcReadError::EndOfInput {
            position,
            needed_bits,
            remaining_bits,
        } => IncompleteError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context: SyntaxContext::Block,
            needed_bits: usize::from(needed_bits),
            remaining_bits,
        }
        .into(),
        VlcReadError::InvalidCode {
            position,
            examined_bits,
        } => MalformedError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context: SyntaxContext::Block,
            kind: MalformedKind::InvalidVlc {
                field: component.size_field(),
                examined_bits,
            },
        }
        .into(),
    })
}

fn read_dc_differential(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    size: u8,
) -> Result<i16, DecodeError> {
    if size == 0 {
        return Ok(0);
    }

    let position = reader.position();
    let raw = reader.read_bits(size).map_err(|error| match error {
        BitReaderError::EndOfInput {
            requested,
            remaining,
            ..
        } => IncompleteError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context: SyntaxContext::Block,
            needed_bits: usize::from(requested),
            remaining_bits: remaining,
        },
        BitReaderError::WidthTooLarge { .. } => {
            unreachable!("DC differentials never exceed the bit-reader width")
        }
        BitReaderError::MarkerBitZero { .. } => unreachable!("read_bits cannot check markers"),
    })?;

    let half_range = 1_u32 << (size - 1);
    let differential = if raw >= half_range {
        i32::try_from(raw).expect("an 11-bit differential fits i32")
    } else {
        i32::try_from(raw + 1).expect("an 11-bit differential fits i32")
            - i32::try_from(2 * half_range).expect("twice an 11-bit half-range fits i32")
    };
    Ok(i16::try_from(differential).expect("an 11-bit signed differential fits i16"))
}

fn skip_to_dc(
    reader: &mut BitReader<'_>,
    mut bit_count: usize,
    base_offset: u64,
) -> Result<(), DecodeError> {
    if bit_count <= reader.remaining() {
        reader.advance_many_validated(bit_count);
        return Ok(());
    }

    while bit_count != 0 {
        let chunk = u8::try_from(bit_count.min(32)).unwrap_or(32);
        if reader.skip_bits(chunk).is_err() {
            return Err(IncompleteError {
                position: StreamPosition::from_relative_bits(base_offset, reader.position()),
                context: SyntaxContext::Block,
                needed_bits: bit_count,
                remaining_bits: reader.remaining(),
            }
            .into());
        }
        bit_count -= usize::from(chunk);
    }
    Ok(())
}
