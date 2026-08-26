/// A checked read failure from [`BitReader`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BitReaderError {
    /// The API supports reading at most 32 bits into one `u32`.
    WidthTooLarge {
        /// Bit position at which the request was made.
        position: usize,
        /// Number of bits requested by the operation.
        requested: u8,
    },
    /// The input ended before all requested bits were available.
    EndOfInput {
        /// Bit position at which the request was made.
        position: usize,
        /// Number of bits requested by the operation.
        requested: u8,
        /// Number of unread bits in the input.
        remaining: usize,
    },
    /// A required marker bit was zero.
    MarkerBitZero {
        /// Position of the zero marker bit.
        position: usize,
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

    /// Returns whether the current position is on a byte boundary.
    #[must_use]
    pub const fn is_byte_aligned(&self) -> bool {
        self.bit_position.is_multiple_of(8)
    }

    /// Number of bits before the next byte boundary.
    #[must_use]
    pub const fn bits_until_byte_aligned(&self) -> u8 {
        match self.bit_position % 8 {
            0 => 0,
            1 => 7,
            2 => 6,
            3 => 5,
            4 => 4,
            5 => 3,
            6 => 2,
            _ => 1,
        }
    }

    /// Reads without advancing the current position.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::read_bits`].
    pub fn peek_bits(&self, count: u8) -> Result<u32, BitReaderError> {
        let mut copy = *self;
        copy.read_bits(count)
    }

    /// Reads between zero and 32 bits as an unsigned integer.
    ///
    /// # Errors
    ///
    /// Returns [`BitReaderError::WidthTooLarge`] for requests above 32 bits or
    /// [`BitReaderError::EndOfInput`] when the slice has too few unread bits.
    pub fn read_bits(&mut self, count: u8) -> Result<u32, BitReaderError> {
        if count > 32 {
            return Err(BitReaderError::WidthTooLarge {
                position: self.bit_position,
                requested: count,
            });
        }
        if usize::from(count) > self.remaining() {
            return Err(BitReaderError::EndOfInput {
                position: self.bit_position,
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

    /// Reads and verifies a required one-bit marker.
    ///
    /// # Errors
    ///
    /// Returns [`BitReaderError::EndOfInput`] when no bit remains or
    /// [`BitReaderError::MarkerBitZero`] when the marker is zero.
    pub fn read_marker_bit(&mut self) -> Result<(), BitReaderError> {
        let position = self.bit_position;
        if self.read_bool()? {
            Ok(())
        } else {
            Err(BitReaderError::MarkerBitZero { position })
        }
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

    /// Advances to the next byte boundary.
    ///
    /// The skipped bits are not constrained to a value.
    ///
    /// # Errors
    ///
    /// Returns [`BitReaderError::EndOfInput`] if the backing slice does not
    /// contain the rest of the current byte.
    pub fn align_to_byte(&mut self) -> Result<(), BitReaderError> {
        self.skip_bits(self.bits_until_byte_aligned())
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
                position: 4,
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
            Err(BitReaderError::WidthTooLarge {
                position: 0,
                requested: 33,
            })
        );
        assert_eq!(reader.position(), 0);
    }

    #[test]
    fn peeks_without_advancing() {
        let mut reader = BitReader::new(&[0b1010_0110]);
        assert_eq!(reader.read_bits(2), Ok(0b10));
        assert_eq!(reader.peek_bits(4), Ok(0b1001));
        assert_eq!(reader.position(), 2);
        assert_eq!(reader.read_bits(4), Ok(0b1001));
    }

    #[test]
    fn aligns_to_the_next_byte() {
        let mut reader = BitReader::new(&[0xff, 0x35]);
        assert!(reader.is_byte_aligned());
        assert_eq!(reader.read_bits(3), Ok(0b111));
        assert_eq!(reader.bits_until_byte_aligned(), 5);
        assert_eq!(reader.align_to_byte(), Ok(()));
        assert!(reader.is_byte_aligned());
        assert_eq!(reader.read_bits(8), Ok(0x35));
    }

    #[test]
    fn checks_marker_bits_after_consuming_them() {
        let mut reader = BitReader::new(&[0b1000_0000]);
        assert_eq!(reader.read_marker_bit(), Ok(()));
        assert_eq!(
            reader.read_marker_bit(),
            Err(BitReaderError::MarkerBitZero { position: 1 })
        );
        assert_eq!(reader.position(), 2);
    }
}
