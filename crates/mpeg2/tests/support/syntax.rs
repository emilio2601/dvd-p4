#![allow(dead_code)]
use crate::support::fixture_bits;
use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, HeaderTraceEvent, MalformedError, MalformedKind, Mpeg2HeaderParser,
    StreamPosition, SyntaxContext, UnsupportedError, UnsupportedKind,
};

pub fn bits(fields: &[(u32, u8)]) -> Vec<u8> {
    let mut bits = fixture_bits::FixtureBits::default();
    for &(value, width) in fields {
        bits.push_checked(value, width);
    }
    bits.finish_padded()
}

pub fn pos(byte_offset: u64, bit_offset: u8) -> StreamPosition {
    StreamPosition {
        byte_offset,
        bit_offset,
    }
}

pub fn malformed(
    position: StreamPosition,
    context: SyntaxContext,
    kind: MalformedKind,
) -> DecodeError {
    DecodeError::Malformed(MalformedError {
        position,
        context,
        kind,
    })
}

pub fn unsupported(
    position: StreamPosition,
    context: SyntaxContext,
    kind: UnsupportedKind,
) -> DecodeError {
    DecodeError::Unsupported(UnsupportedError {
        position,
        context,
        kind,
    })
}

pub fn start_code_offsets(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(4)
        .enumerate()
        .filter_map(|(index, window)| (window[..3] == [0, 0, 1]).then_some(index))
        .collect()
}

pub fn header_trace(
    bytes: &[u8],
    max_unit_bytes: usize,
) -> Result<Vec<HeaderTraceEvent>, DecodeError> {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits {
        max_unit_bytes,
        ..DecodeLimits::default()
    });
    let mut events = Vec::new();
    parser.push(bytes, |event| events.push(event))?;
    parser.finish(|event| events.push(event))?;
    Ok(events)
}

pub fn sequence_display(
    video: u8,
    colour: Option<(u8, u8, u8)>,
    width: u16,
    height: u16,
) -> Vec<u8> {
    let mut fields = vec![
        (2, 4),
        (u32::from(video), 3),
        (u32::from(colour.is_some()), 1),
    ];
    if let Some((r, t, m)) = colour {
        fields.extend([(u32::from(r), 8), (u32::from(t), 8), (u32::from(m), 8)]);
    }
    fields.extend([(u32::from(width), 14), (1, 1), (u32::from(height), 14)]);
    bits(&fields)
}

pub fn ordered_intra_matrix() -> [u8; 64] {
    let mut matrix =
        core::array::from_fn(|index| u8::try_from(index).expect("8x8 matrix index fits a byte"));
    matrix[0] = 8;
    matrix
}

// H.262 (02/2000), 7.3 and Figure 7-2. Independent expected raster for
// transmitted [8, 1, 2, ..., 63]; never reads a production scan table.
pub const ORDERED_INTRA_RASTER: [u8; 64] = [
    8, 1, 5, 6, 14, 15, 27, 28, 2, 4, 7, 13, 16, 26, 29, 42, 3, 8, 12, 17, 25, 30, 41, 43, 9, 11,
    18, 24, 31, 40, 44, 53, 10, 19, 23, 32, 39, 45, 52, 54, 20, 22, 33, 38, 46, 51, 55, 60, 21, 34,
    37, 47, 50, 56, 59, 61, 35, 36, 48, 49, 57, 58, 62, 63,
];
