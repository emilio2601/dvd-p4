use crate::DecodeError;

pub(crate) struct Bits<'a> {
    data: &'a [u8],
    pub(crate) position: usize,
}

impl<'a> Bits<'a> {
    pub(crate) const fn new(data: &'a [u8], position: usize) -> Self {
        Self { data, position }
    }

    pub(crate) fn read(&mut self, count: usize) -> Result<u16, DecodeError> {
        if count > 16 || self.position + count > self.data.len() * 8 {
            return Err(DecodeError::TruncatedBits {
                bit: self.position,
                needed: count,
            });
        }
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1)
                | u16::from((self.data[self.position / 8] >> (7 - self.position % 8)) & 1);
            self.position += 1;
        }
        Ok(value)
    }

    pub(crate) fn flag(&mut self) -> Result<bool, DecodeError> {
        Ok(self.read(1)? != 0)
    }

    pub(crate) fn skip(&mut self, count: usize) -> Result<(), DecodeError> {
        if count > self.data.len() * 8 - self.position {
            return Err(DecodeError::TruncatedBits {
                bit: self.position,
                needed: count,
            });
        }
        self.position += count;
        Ok(())
    }

    pub(crate) fn optional(&mut self, count: usize) -> Result<(), DecodeError> {
        if self.flag()? {
            self.skip(count)?;
        }
        Ok(())
    }
}
