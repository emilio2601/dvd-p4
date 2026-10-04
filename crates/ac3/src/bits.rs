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
        if count == 0 {
            return Ok(0);
        }
        let offset = self.position % 8;
        let byte_count = (offset + count).div_ceil(8);
        let mut word = 0_u32;
        for &byte in &self.data[self.position / 8..self.position / 8 + byte_count] {
            word = (word << 8) | u32::from(byte);
        }
        let shift = byte_count * 8 - offset - count;
        self.position += count;
        Ok(u16::try_from((word >> shift) & ((1_u32 << count) - 1))
            .expect("at most 16 bits were selected"))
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

#[cfg(test)]
mod tests {
    use super::Bits;

    #[test]
    fn reads_every_alignment_and_width_without_crossing_input() {
        let data = [0x12, 0xa5, 0x3c, 0xe7];
        for start in 0..=data.len() * 8 {
            for count in 0..=16 {
                let mut bits = Bits::new(&data, start);
                if start + count > data.len() * 8 {
                    assert!(bits.read(count).is_err());
                    assert_eq!(bits.position, start);
                    continue;
                }
                let mut expected = 0_u16;
                for position in start..start + count {
                    expected =
                        (expected << 1) | u16::from((data[position / 8] >> (7 - position % 8)) & 1);
                }
                assert_eq!(
                    bits.read(count).unwrap(),
                    expected,
                    "start={start} count={count}"
                );
                assert_eq!(bits.position, start + count);
            }
        }
    }
}
