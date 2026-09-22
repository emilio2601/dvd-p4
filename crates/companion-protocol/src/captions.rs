//! Canonical displayed caption memories. This encoding contains presentation
//! state, not CEA-608 commands. Each cell uses a Unicode scalar (u32 LE),
//! colour (u8), and attributes (underline bit 0, italics bit 1, flash bit 2).
use crate::ProtocolError;
use dvd_p4_cea608::{Cell, Screen};

pub const CHANNELS: usize = 4;
pub const CELL_BYTES: usize = 6;
pub const SNAPSHOT_BYTES: usize = CHANNELS * 480 * CELL_BYTES;

/// Encodes all four displayed memories into caller-owned storage.
/// # Errors
/// Rejects incorrect sizes or invalid cell colours. No allocation is used.
pub fn encode(screens: &[Screen], output: &mut [u8]) -> Result<(), ProtocolError> {
    if screens.len() != CHANNELS || output.len() != SNAPSHOT_BYTES {
        return Err(ProtocolError::InvalidValue("caption snapshot length"));
    }
    if screens.iter().flatten().any(|cell| cell.colour > 6) {
        return Err(ProtocolError::InvalidValue("caption cell colour"));
    }
    for (cell, bytes) in screens
        .iter()
        .flatten()
        .zip(output.as_chunks_mut::<CELL_BYTES>().0.iter_mut())
    {
        bytes[..4].copy_from_slice(&u32::from(cell.glyph).to_le_bytes());
        bytes[4] = cell.colour;
        bytes[5] =
            u8::from(cell.underline) | (u8::from(cell.italics) << 1) | (u8::from(cell.flash) << 2);
    }
    Ok(())
}

fn cell(bytes: &[u8]) -> Result<Cell, ProtocolError> {
    let glyph = char::from_u32(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        .ok_or(ProtocolError::InvalidValue("caption glyph"))?;
    if bytes[4] > 6 || bytes[5] & !7 != 0 {
        return Err(ProtocolError::InvalidValue("caption attributes"));
    }
    Ok(Cell {
        glyph,
        colour: bytes[4],
        underline: bytes[5] & 1 != 0,
        italics: bytes[5] & 2 != 0,
        flash: bytes[5] & 4 != 0,
    })
}

/// Decodes a complete snapshot into caller-owned memories. Validation completes
/// before any output cell changes, so malformed packets preserve the old state.
/// # Errors
/// Rejects incorrect sizes, invalid Unicode scalars, colours, or attribute bits.
pub fn decode(input: &[u8], screens: &mut [Screen]) -> Result<(), ProtocolError> {
    if input.len() != SNAPSHOT_BYTES || screens.len() != CHANNELS {
        return Err(ProtocolError::InvalidValue("caption snapshot length"));
    }
    for bytes in input.as_chunks::<CELL_BYTES>().0 {
        cell(bytes)?;
    }
    for (output, bytes) in screens
        .iter_mut()
        .flatten()
        .zip(input.as_chunks::<CELL_BYTES>().0)
    {
        *output = cell(bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_cells_preserve_all_channels_and_attributes() {
        let mut bytes = [0; SNAPSHOT_BYTES];
        bytes[..6].copy_from_slice(&[0x48, 0, 0, 0, 4, 5]);
        bytes[SNAPSHOT_BYTES - 6..].copy_from_slice(&[0xe9, 0, 0, 0, 2, 2]);
        let mut screens = [[Cell::EMPTY; 480]; 4];
        decode(&bytes, &mut screens).unwrap();
        assert_eq!(
            screens[0][0],
            Cell {
                glyph: 'H',
                colour: 4,
                underline: true,
                italics: false,
                flash: true
            }
        );
        assert_eq!(
            screens[3][479],
            Cell {
                glyph: 'é',
                colour: 2,
                underline: false,
                italics: true,
                flash: false
            }
        );
        let mut encoded = [0xff; SNAPSHOT_BYTES];
        encode(&screens, &mut encoded).unwrap();
        assert_eq!(bytes, encoded);
    }
    #[test]
    fn malformed_last_cell_does_not_partially_replace_memories() {
        let mut screens = [[Cell::EMPTY; 480]; 4];
        screens[0][0].glyph = 'Q';
        let expected = screens;
        let mut bytes = [0; SNAPSHOT_BYTES];
        for tail in [
            [0, 0xd8, 0, 0, 0, 0],
            [0, 0, 0x11, 0, 0, 0],
            [0, 0, 0, 0, 7, 0],
            [0, 0, 0, 0, 0, 8],
        ] {
            bytes[SNAPSHOT_BYTES - 6..].copy_from_slice(&tail);
            assert!(decode(&bytes, &mut screens).is_err());
            assert_eq!(screens, expected);
        }
        assert!(decode(&bytes[..SNAPSHOT_BYTES - 1], &mut screens).is_err());
        assert!(encode(&screens[..3], &mut bytes).is_err());
    }
}
