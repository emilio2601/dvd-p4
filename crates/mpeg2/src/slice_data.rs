//! Syntax helpers shared by progressive I- and P-picture slice data.

use crate::{
    BitReader, DecodeError, StartCodeUnit, SyntaxContext,
    sequence::{read_bits, require_zero_tail},
};

const SLICE_END_LOOKAHEAD_BITS: usize = 23;

pub(crate) fn slice_ends_after(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
) -> Result<bool, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;
    slice_ends_after_reader(&reader, base_offset)
}

pub(crate) fn slice_ends_after_reader(
    reader: &BitReader<'_>,
    base_offset: u64,
) -> Result<bool, DecodeError> {
    let mut lookahead_reader = *reader;
    let lookahead_bits = lookahead_reader.remaining().min(SLICE_END_LOOKAHEAD_BITS);
    let lookahead = read_bits(
        &mut lookahead_reader,
        u8::try_from(lookahead_bits).unwrap_or_default(),
        base_offset,
        SyntaxContext::Macroblock,
    )?;
    if lookahead != 0 {
        return Ok(false);
    }

    let mut padding = *reader;
    require_zero_tail(&mut padding, base_offset, SyntaxContext::Macroblock)?;
    Ok(true)
}

fn skip_to_offset(
    reader: &mut BitReader<'_>,
    mut bit_count: usize,
    base_offset: u64,
) -> Result<(), DecodeError> {
    if bit_count <= reader.remaining() {
        reader.advance_many_validated(bit_count);
        return Ok(());
    }

    // Keep exact malformed-offset diagnostics without making the valid hot
    // path walk the already-consumed slice prefix again.
    while bit_count != 0 {
        let chunk = u8::try_from(bit_count.min(32)).unwrap_or(32);
        read_bits(reader, chunk, base_offset, SyntaxContext::Macroblock)?;
        bit_count -= usize::from(chunk);
    }
    Ok(())
}
