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
    #[inline]
    pub fn peek_bits(&self, count: u8) -> Result<u32, BitReaderError> {
        self.validate_count(count)?;
        Ok(self.extract_bits(count))
    }

    /// Returns the next sixteen bits after the caller has established that
    /// they are available.
    ///
    /// This fixed-width path avoids the general byte-window loop for hot VLC
    /// lookups while retaining [`Self::peek_bits`] as the checked interface.
    #[cfg_attr(target_os = "espidf", allow(unsafe_code))]
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn peek_u16_validated(&self) -> u16 {
        debug_assert!(self.remaining() >= 16);
        let byte_index = self.bit_position / 8;
        let bit_offset = self.bit_position % 8;
        #[cfg(target_os = "espidf")]
        let byte = |offset: usize| {
            // SAFETY: sixteen remaining bits cover two bytes at alignment zero
            // and three bytes at every other bit alignment, matching exactly
            // the accesses below.
            unsafe { *self.bytes.get_unchecked(byte_index + offset) }
        };
        #[cfg(not(target_os = "espidf"))]
        let byte = |offset: usize| self.bytes[byte_index + offset];
        if bit_offset == 0 {
            u16::from_be_bytes([byte(0), byte(1)])
        } else {
            let window =
                (u32::from(byte(0)) << 16) | (u32::from(byte(1)) << 8) | u32::from(byte(2));
            u16::try_from((window >> (8 - bit_offset)) & u32::from(u16::MAX))
                .expect("the fixed window is masked to sixteen bits")
        }
    }

    /// Returns the next sixteen bits using one unaligned halfword prefix.
    ///
    /// The ESP32-P4 coefficient loop uses its supported unaligned scalar load
    /// and one following byte instead of assembling and byte-swapping a full
    /// four-byte word for every run-level symbol.
    #[cfg_attr(target_os = "espidf", allow(unsafe_code))]
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn peek_u16_wide_validated(&self) -> u16 {
        debug_assert!(self.remaining() >= 16);
        #[cfg(target_os = "espidf")]
        {
            let byte_index = self.bit_position / 8;
            let bit_offset = self.bit_position % 8;
            // SAFETY: sixteen remaining bits cover the two-byte prefix. At a
            // nonzero bit offset they also cover at least one bit of the next
            // byte, which proves that byte exists.
            let prefix = unsafe {
                core::ptr::read_unaligned(self.bytes.as_ptr().add(byte_index).cast::<u16>())
            };
            let prefix = prefix.rotate_left(8);
            if bit_offset == 0 {
                prefix
            } else {
                // SAFETY: the argument above establishes the third byte.
                let next = unsafe { *self.bytes.get_unchecked(byte_index + 2) };
                extract_u16_from_be_prefix(prefix, next, bit_offset)
            }
        }
        #[cfg(not(target_os = "espidf"))]
        {
            self.peek_u16_validated()
        }
    }

    /// Returns whether the next 23 bits are zero after the caller has
    /// established that they are available.
    ///
    /// Slice termination tests this fixed width after every macroblock. The
    /// specialized window avoids the general variable-length byte loop.
    #[cfg_attr(target_os = "espidf", allow(unsafe_code))]
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn next_u23_is_zero_validated(&self) -> bool {
        const MASK: u32 = (1 << 23) - 1;

        debug_assert!(self.remaining() >= 23);
        let byte_index = self.bit_position / 8;
        let bit_offset = self.bit_position % 8;
        #[cfg(target_os = "espidf")]
        let byte = |offset: usize| {
            // SAFETY: 23 remaining bits cover three bytes at bit offsets zero
            // and one, and four bytes at offsets two through seven.
            unsafe { *self.bytes.get_unchecked(byte_index + offset) }
        };
        #[cfg(not(target_os = "espidf"))]
        let byte = |offset: usize| self.bytes[byte_index + offset];

        if bit_offset <= 1 {
            let window =
                (u32::from(byte(0)) << 16) | (u32::from(byte(1)) << 8) | u32::from(byte(2));
            ((window >> (1 - bit_offset)) & MASK) == 0
        } else {
            let window = (u32::from(byte(0)) << 24)
                | (u32::from(byte(1)) << 16)
                | (u32::from(byte(2)) << 8)
                | u32::from(byte(3));
            ((window >> (9 - bit_offset)) & MASK) == 0
        }
    }

    /// Reads between zero and 32 bits as an unsigned integer.
    ///
    /// # Errors
    ///
    /// Returns [`BitReaderError::WidthTooLarge`] for requests above 32 bits or
    /// [`BitReaderError::EndOfInput`] when the slice has too few unread bits.
    #[inline]
    pub fn read_bits(&mut self, count: u8) -> Result<u32, BitReaderError> {
        self.validate_count(count)?;
        let value = self.extract_bits(count);
        self.bit_position += usize::from(count);
        Ok(value)
    }

    #[inline]
    fn validate_count(&self, count: u8) -> Result<(), BitReaderError> {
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
        Ok(())
    }

    #[inline]
    fn extract_bits(&self, count: u8) -> u32 {
        if count == 0 {
            return 0;
        }
        let first_byte = self.bit_position / 8;
        let first_bit = self.bit_position % 8;
        let bit_count = usize::from(count);
        let byte_count = (first_bit + bit_count).div_ceil(8);
        let mut window = 0_u64;
        for &byte in &self.bytes[first_byte..first_byte + byte_count] {
            window = (window << 8) | u64::from(byte);
        }

        let trailing_bits = byte_count * 8 - first_bit - bit_count;
        let mask = (1_u64 << count) - 1;
        u32::try_from((window >> trailing_bits) & mask).expect("a masked 32-bit window fits u32")
    }

    /// Reads one bit as a Boolean.
    ///
    /// # Errors
    ///
    /// Returns [`BitReaderError::EndOfInput`] when no bit remains.
    #[cfg_attr(target_os = "espidf", allow(unsafe_code))]
    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, BitReaderError> {
        if self.bit_position == self.bytes.len() * 8 {
            return Err(BitReaderError::EndOfInput {
                position: self.bit_position,
                requested: 1,
                remaining: 0,
            });
        }
        let byte_index = self.bit_position / 8;
        let shift = 7 - self.bit_position % 8;
        #[cfg(target_os = "espidf")]
        // SAFETY: the nonempty check above proves `byte_index` is in range.
        let byte = unsafe { *self.bytes.get_unchecked(byte_index) };
        #[cfg(not(target_os = "espidf"))]
        let byte = self.bytes[byte_index];
        self.bit_position += 1;
        Ok(byte & (1 << shift) != 0)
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
        self.validate_count(count)?;
        self.bit_position += usize::from(count);
        Ok(())
    }

    #[inline]
    pub(crate) fn advance_validated(&mut self, count: u8) {
        debug_assert!(usize::from(count) <= self.remaining());
        self.bit_position += usize::from(count);
    }

    #[inline]
    pub(crate) fn advance_many_validated(&mut self, count: usize) {
        debug_assert!(count <= self.remaining());
        self.bit_position += count;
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

#[cfg(any(target_os = "espidf", test))]
// This three-operation helper is part of every wide VLC peek. Keeping it in
// the caller produced the measured P4 coefficient-decode improvement.
#[allow(clippy::inline_always)]
#[inline(always)]
fn extract_u16_from_be_prefix(prefix: u16, next: u8, bit_offset: usize) -> u16 {
    debug_assert!((1..8).contains(&bit_offset));
    let word = (u32::from(prefix) << 8) | u32::from(next);
    u16::try_from((word >> (8 - bit_offset)) & u32::from(u16::MAX))
        .expect("the fixed window is masked to sixteen bits")
}

#[cfg(test)]
mod tests {
    use super::{BitReader, BitReaderError, extract_u16_from_be_prefix};

    fn reference_read(bytes: &[u8], position: usize, count: u8) -> Result<u32, BitReaderError> {
        if count > 32 {
            return Err(BitReaderError::WidthTooLarge {
                position,
                requested: count,
            });
        }
        let remaining = bytes.len() * 8 - position;
        if usize::from(count) > remaining {
            return Err(BitReaderError::EndOfInput {
                position,
                requested: count,
                remaining,
            });
        }

        let mut value = 0_u32;
        for bit_position in position..position + usize::from(count) {
            let byte = bytes[bit_position / 8];
            let shift = 7 - (bit_position % 8);
            value = (value << 1) | u32::from((byte >> shift) & 1);
        }
        Ok(value)
    }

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

    #[test]
    fn optimized_reads_and_skips_match_bitwise_reference() {
        for seed in 0_u8..4 {
            let mut bytes = [0_u8; 12];
            let mut state = u32::from(seed) + 1;
            for byte in &mut bytes {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *byte = state.to_be_bytes()[0];
            }

            for position in 0..=bytes.len() * 8 {
                for count in 0_u8..=33 {
                    let expected = reference_read(&bytes, position, count);
                    let mut reader = BitReader {
                        bytes: &bytes,
                        bit_position: position,
                    };

                    assert_eq!(reader.peek_bits(count), expected);
                    assert_eq!(reader.position(), position);
                    assert_eq!(reader.read_bits(count), expected);
                    assert_eq!(
                        reader.position(),
                        if expected.is_ok() {
                            position + usize::from(count)
                        } else {
                            position
                        }
                    );

                    let mut skipped = BitReader {
                        bytes: &bytes,
                        bit_position: position,
                    };
                    assert_eq!(skipped.skip_bits(count), expected.map(|_| ()));
                    assert_eq!(skipped.position(), reader.position());
                }
            }
        }
    }

    #[test]
    fn fixed_sixteen_bit_peek_matches_bit_bases_at_every_alignment() {
        for expected in [0, u16::MAX, 0xaaaa, 0x5555]
            .into_iter()
            .chain((0..16).flat_map(|bit| [1_u16 << bit, !(1_u16 << bit)]))
        {
            for position in 0_u8..8 {
                let framed = u32::from(expected) << (8 - position);
                let encoded = framed.to_be_bytes();
                let mut reader = BitReader::new(&encoded[1..]);
                reader.advance_many_validated(usize::from(position));

                assert_eq!(reader.peek_u16_validated(), expected);
                assert_eq!(reader.position(), usize::from(position));
            }
        }
    }

    #[test]
    fn wide_word_peek_formula_matches_every_alignment() {
        let bytes = [0x93, 0x5a, 0xc7, 0x2e];
        let prefix = u16::from_be_bytes([bytes[0], bytes[1]]);
        assert_eq!(u32::from(prefix), reference_read(&bytes, 0, 16).unwrap());
        for bit_offset in 1..8 {
            let expected = reference_read(&bytes, bit_offset, 16).unwrap();
            assert_eq!(
                u32::from(extract_u16_from_be_prefix(prefix, bytes[2], bit_offset)),
                expected
            );
        }
    }

    #[test]
    fn fixed_twenty_three_bit_zero_test_covers_each_window_boundary() {
        for position in 0..8 {
            // Exercise set bits inside and outside the 23-bit window, plus all zeroes.
            for set_bit in 0..=40 {
                let mut bytes = [0_u8; 5];
                if set_bit < 40 {
                    bytes[set_bit / 8] = 1 << (7 - set_bit % 8);
                }
                let mut reader = BitReader::new(&bytes);
                reader.advance_many_validated(position);
                assert_eq!(
                    reader.next_u23_is_zero_validated(),
                    !(position..position + 23).contains(&set_bit),
                    "position={position} set_bit={set_bit}"
                );
                assert_eq!(reader.position(), position);
            }
        }
    }
}
