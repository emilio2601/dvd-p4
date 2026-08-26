/// A checked read failure from [`BitReader`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BitReaderError {
    /// The API supports reading at most 32 bits into one `u32`.
    WidthTooLarge {
        /// Number of bits requested by the operation.
        requested: u8,
    },
    /// The input ended before all requested bits were available.
    EndOfInput {
        /// Number of bits requested by the operation.
        requested: u8,
        /// Number of unread bits in the input.
        remaining: usize,
    },
}

/// MSB-first reader over an immutable byte slice.
#[derive(Clone, Copy, Debug)]
pub struct BitReader<'a> {
    bytes: &'a [u8],
    bit_position: usize,
}

impl<'a> BitReader<'a> {
    /// Creates a reader positioned at the first, most-significant bit.
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            bit_position: 0,
        }
    }

    /// Absolute bit position from the start of the slice.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.bit_position
    }

    /// Number of unread bits.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.bytes.len() * 8 - self.bit_position
    }

    /// Returns whether no unread bits remain.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    /// Reads between zero and 32 bits as an unsigned integer.
    ///
    /// # Errors
    ///
    /// Returns [`BitReaderError::WidthTooLarge`] for requests above 32 bits or
    /// [`BitReaderError::EndOfInput`] when the slice has too few unread bits.
    pub fn read_bits(&mut self, count: u8) -> Result<u32, BitReaderError> {
        if count > 32 {
            return Err(BitReaderError::WidthTooLarge { requested: count });
        }
        if usize::from(count) > self.remaining() {
            return Err(BitReaderError::EndOfInput {
                requested: count,
                remaining: self.remaining(),
            });
        }

        let mut value = 0_u32;
        for _ in 0..count {
            let byte = self.bytes[self.bit_position / 8];
            let shift = 7 - (self.bit_position % 8);
            value = (value << 1) | u32::from((byte >> shift) & 1);
            self.bit_position += 1;
        }
        Ok(value)
    }

    /// Reads one bit as a Boolean.
    ///
    /// # Errors
    ///
    /// Returns [`BitReaderError::EndOfInput`] when no bit remains.
    pub fn read_bool(&mut self) -> Result<bool, BitReaderError> {
        self.read_bits(1).map(|bit| bit != 0)
    }

    /// Advances without returning the skipped bits.
    ///
    /// # Errors
    ///
    /// Returns a [`BitReaderError`] under the same conditions as
    /// [`Self::read_bits`].
    pub fn skip_bits(&mut self, count: u8) -> Result<(), BitReaderError> {
        self.read_bits(count).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::{BitReader, BitReaderError};

    #[test]
    fn reads_across_byte_boundaries_msb_first() {
        let mut reader = BitReader::new(&[0b1011_0010, 0b0110_1001]);
        assert_eq!(reader.read_bits(3), Ok(0b101));
        assert_eq!(reader.read_bits(7), Ok(0b100_1001));
        assert_eq!(reader.read_bits(6), Ok(0b10_1001));
        assert!(reader.is_empty());
    }

    #[test]
    fn failed_read_does_not_advance() {
        let mut reader = BitReader::new(&[0xff]);
        assert_eq!(reader.read_bits(4), Ok(0xf));
        assert_eq!(
            reader.read_bits(5),
            Err(BitReaderError::EndOfInput {
                requested: 5,
                remaining: 4,
            })
        );
        assert_eq!(reader.position(), 4);
    }

    #[test]
    fn zero_bit_read_is_valid() {
        let mut reader = BitReader::new(&[]);
        assert_eq!(reader.read_bits(0), Ok(0));
    }

    #[test]
    fn rejects_reads_wider_than_the_return_type() {
        let mut reader = BitReader::new(&[0; 8]);
        assert_eq!(
            reader.read_bits(33),
            Err(BitReaderError::WidthTooLarge { requested: 33 })
        );
        assert_eq!(reader.position(), 0);
    }
}
