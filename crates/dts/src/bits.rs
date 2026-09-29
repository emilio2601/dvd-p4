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
        for bit in self.cursor..self.cursor + width {
            value = (value << 1) | u32::from((self.bytes[bit / 8] >> (7 - bit % 8)) & 1);
        }
        self.cursor += width;
        Ok(value)
    }
}
