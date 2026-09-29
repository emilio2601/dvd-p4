//! Checked MSB-first bit access for Core syntax.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Truncated;

pub(crate) struct Bits<'a> {
    bytes: &'a [u8],
    cursor: usize,
}

impl<'a> Bits<'a> {
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, cursor: 0 }
    }

    pub(crate) const fn offset(&self) -> usize {
        self.cursor
    }

    pub(crate) const fn remaining(&self) -> usize {
        self.bytes.len() * 8 - self.cursor
    }

    pub(crate) fn set_offset(&mut self, offset: usize) -> Result<(), Truncated> {
        if offset > self.bytes.len() * 8 {
            return Err(Truncated);
        }
        self.cursor = offset;
        Ok(())
    }

    pub(crate) fn read(&mut self, width: usize) -> Result<u32, Truncated> {
        if width > 32 || self.cursor.checked_add(width).ok_or(Truncated)? > self.bytes.len() * 8 {
            return Err(Truncated);
        }
        let mut value = 0_u32;
        let mut remaining = width;
        while remaining != 0 {
            let within = self.cursor % 8;
            let take = remaining.min(8 - within);
            let byte = self.bytes[self.cursor / 8];
            let chunk = u32::from(byte >> (8 - within - take)) & ((1_u32 << take) - 1);
            value = (value << take) | chunk;
            self.cursor += take;
            remaining -= take;
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::Bits;

    #[test]
    fn byte_chunks_match_msb_first_bit_reference() {
        let bytes = [0x95, 0x3a, 0xc7, 0x00, 0xff, 0x61, 0x2d];
        for start in 0..=bytes.len() * 8 {
            for width in 0..=32 {
                let mut bits = Bits::new(&bytes);
                bits.set_offset(start).unwrap();
                if start + width > bytes.len() * 8 {
                    assert!(bits.read(width).is_err());
                    assert_eq!(bits.offset(), start);
                    continue;
                }
                let expected = (start..start + width).fold(0_u32, |value, bit| {
                    (value << 1) | u32::from((bytes[bit / 8] >> (7 - bit % 8)) & 1)
                });
                assert_eq!(
                    bits.read(width),
                    Ok(expected),
                    "start={start} width={width}"
                );
                assert_eq!(bits.offset(), start + width);
            }
        }
    }
}
