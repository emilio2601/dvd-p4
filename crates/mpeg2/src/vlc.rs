//! Checked, allocation-free variable-length-code lookup.

use crate::BitReader;

/// One MSB-first variable-length code and its decoded value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VlcEntry<T> {
    /// Code bits stored in the least-significant `bit_len` bits.
    pub code: u32,
    /// Number of significant code bits, from 1 through 32.
    pub bit_len: u8,
    /// Value produced by this code.
    pub value: T,
}

impl<T> VlcEntry<T> {
    /// Declares one VLC entry. [`VlcTable::new`] validates the code set.
    pub const fn new(code: u32, bit_len: u8, value: T) -> Self {
        Self {
            code,
            bit_len,
            value,
        }
    }
}

/// Invalid VLC table declaration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VlcTableError {
    /// A table must contain at least one entry.
    Empty,
    /// One code has zero bits or exceeds the 32-bit reader width.
    InvalidBitLength {
        /// Index of the invalid entry.
        entry: usize,
        /// Declared bit length.
        bit_len: u8,
    },
    /// A code has set bits above its declared width.
    CodeOutsideWidth {
        /// Index of the invalid entry.
        entry: usize,
        /// Declared code value.
        code: u32,
        /// Declared bit length.
        bit_len: u8,
    },
    /// Two entries duplicate a code or one code prefixes another.
    PrefixConflict {
        /// First conflicting entry.
        first: usize,
        /// Second conflicting entry.
        second: usize,
    },
}

/// Failure to decode one value from a valid VLC table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VlcReadError {
    /// Input ended while the available bits remained a valid code prefix.
    EndOfInput {
        /// Reader-relative bit position where the code begins.
        position: usize,
        /// Shortest total code length that could complete this prefix.
        needed_bits: u8,
        /// Bits available from `position`.
        remaining_bits: usize,
    },
    /// The observed prefix cannot name any table entry.
    InvalidCode {
        /// Reader-relative bit position where the code begins.
        position: usize,
        /// Number of bits sufficient to reject the prefix.
        examined_bits: u8,
    },
}

/// Validated, allocation-free VLC table borrowing immutable entries.
#[derive(Clone, Copy, Debug)]
pub struct VlcTable<'a, T> {
    entries: &'a [VlcEntry<T>],
    max_bit_len: u8,
}

impl<'a, T> VlcTable<'a, T> {
    /// Validates a prefix-free code table.
    ///
    /// # Errors
    ///
    /// Returns a typed declaration error for empty, out-of-range, or
    /// prefix-conflicting entries.
    pub const fn new(entries: &'a [VlcEntry<T>]) -> Result<Self, VlcTableError> {
        if entries.is_empty() {
            return Err(VlcTableError::Empty);
        }
        let mut max_bit_len = 0_u8;
        let mut index = 0;
        while index < entries.len() {
            let entry = &entries[index];
            if entry.bit_len == 0 || entry.bit_len > 32 {
                return Err(VlcTableError::InvalidBitLength {
                    entry: index,
                    bit_len: entry.bit_len,
                });
            }
            if entry.bit_len < 32 && entry.code >= (1_u32 << entry.bit_len) {
                return Err(VlcTableError::CodeOutsideWidth {
                    entry: index,
                    code: entry.code,
                    bit_len: entry.bit_len,
                });
            }
            if entry.bit_len > max_bit_len {
                max_bit_len = entry.bit_len;
            }
            index += 1;
        }
        match validate_prefixes(entries) {
            Ok(()) => {}
            Err(error) => return Err(error),
        }
        Ok(Self {
            entries,
            max_bit_len,
        })
    }

    /// Longest code length in this table.
    #[must_use]
    pub const fn max_bit_len(self) -> u8 {
        self.max_bit_len
    }
}

impl<T: Copy> VlcTable<'_, T> {
    /// Reads one table value without advancing on failure.
    ///
    /// # Errors
    ///
    /// Returns [`VlcReadError::EndOfInput`] only when the available bits are a
    /// prefix of a longer code. A prefix that cannot be completed is
    /// [`VlcReadError::InvalidCode`], even at end of input.
    pub fn read(self, reader: &mut BitReader<'_>) -> Result<T, VlcReadError> {
        let position = reader.position();
        let available = reader.remaining().min(usize::from(self.max_bit_len));
        let available_bits = u8::try_from(available).unwrap_or(self.max_bit_len);
        for bit_len in 1..=available_bits {
            let Ok(prefix) = reader.peek_bits(bit_len) else {
                return Err(VlcReadError::EndOfInput {
                    position,
                    needed_bits: bit_len,
                    remaining_bits: reader.remaining(),
                });
            };
            if let Some(entry) = self
                .entries
                .iter()
                .find(|entry| entry.bit_len == bit_len && entry.code == prefix)
            {
                if reader.skip_bits(bit_len).is_err() {
                    return Err(VlcReadError::EndOfInput {
                        position,
                        needed_bits: bit_len,
                        remaining_bits: reader.remaining(),
                    });
                }
                return Ok(entry.value);
            }
        }

        let Ok(prefix) = reader.peek_bits(available_bits) else {
            return Err(VlcReadError::EndOfInput {
                position,
                needed_bits: available_bits,
                remaining_bits: reader.remaining(),
            });
        };
        if available_bits < self.max_bit_len
            && let Some(needed_bits) = self.shortest_completion(prefix, available_bits)
        {
            return Err(VlcReadError::EndOfInput {
                position,
                needed_bits,
                remaining_bits: available,
            });
        }

        Err(VlcReadError::InvalidCode {
            position,
            examined_bits: available_bits,
        })
    }

    fn shortest_completion(self, prefix: u32, prefix_len: u8) -> Option<u8> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.bit_len > prefix_len
                    && leading_bits(entry.code, entry.bit_len, prefix_len) == prefix
            })
            .map(|entry| entry.bit_len)
            .min()
    }
}

const fn validate_prefixes<T>(entries: &[VlcEntry<T>]) -> Result<(), VlcTableError> {
    let mut first_index = 0;
    while first_index < entries.len() {
        let first = &entries[first_index];
        let mut second_index = first_index + 1;
        while second_index < entries.len() {
            let second = &entries[second_index];
            let prefix_len = if first.bit_len < second.bit_len {
                first.bit_len
            } else {
                second.bit_len
            };
            if leading_bits(first.code, first.bit_len, prefix_len)
                == leading_bits(second.code, second.bit_len, prefix_len)
            {
                return Err(VlcTableError::PrefixConflict {
                    first: first_index,
                    second: second_index,
                });
            }
            second_index += 1;
        }
        first_index += 1;
    }
    Ok(())
}

const fn leading_bits(code: u32, code_len: u8, prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else {
        code >> (code_len - prefix_len)
    }
}

#[cfg(test)]
mod tests {
    use super::{VlcEntry, VlcReadError, VlcTable, VlcTableError};
    use crate::BitReader;

    const ENTRIES: &[VlcEntry<char>] = &[
        VlcEntry::new(0b0, 1, 'a'),
        VlcEntry::new(0b10, 2, 'b'),
        VlcEntry::new(0b110, 3, 'c'),
    ];

    #[test]
    fn reads_every_independent_prefix_without_overconsuming() {
        let table = VlcTable::new(ENTRIES).expect("test table is prefix-free");
        for (bytes, skipped, expected, end) in [
            (&[0b0111_1111][..], 0, 'a', 1),
            (&[0b0101_1111][..], 1, 'b', 3),
            (&[0b1110_1111][..], 1, 'c', 4),
        ] {
            let mut reader = BitReader::new(bytes);
            reader.skip_bits(skipped).expect("fixture skip is valid");
            assert_eq!(table.read(&mut reader), Ok(expected));
            assert_eq!(reader.position(), end);
        }
    }

    #[test]
    fn distinguishes_a_truncated_prefix_from_an_invalid_code() {
        let table = VlcTable::new(ENTRIES).expect("test table is prefix-free");
        let mut truncated = BitReader::new(&[0b0000_0011]);
        truncated.skip_bits(6).expect("leave the prefix 11");
        assert_eq!(
            table.read(&mut truncated),
            Err(VlcReadError::EndOfInput {
                position: 6,
                needed_bits: 3,
                remaining_bits: 2,
            })
        );
        assert_eq!(truncated.position(), 6);

        let mut invalid = BitReader::new(&[0b1110_0000]);
        assert_eq!(
            table.read(&mut invalid),
            Err(VlcReadError::InvalidCode {
                position: 0,
                examined_bits: 3,
            })
        );
        assert_eq!(invalid.position(), 0);
    }

    #[test]
    fn rejects_invalid_table_declarations() {
        assert_eq!(
            VlcTable::<u8>::new(&[]).expect_err("empty table must fail"),
            VlcTableError::Empty
        );
        assert_eq!(
            VlcTable::new(&[VlcEntry::new(0, 0, 1_u8)]).expect_err("zero-bit entry must fail"),
            VlcTableError::InvalidBitLength {
                entry: 0,
                bit_len: 0,
            }
        );
        assert_eq!(
            VlcTable::new(&[VlcEntry::new(0b100, 2, 1_u8)])
                .expect_err("out-of-width code must fail"),
            VlcTableError::CodeOutsideWidth {
                entry: 0,
                code: 0b100,
                bit_len: 2,
            }
        );
        assert_eq!(
            VlcTable::new(&[VlcEntry::new(0b1, 1, 1_u8), VlcEntry::new(0b10, 2, 2)])
                .expect_err("prefix conflict must fail"),
            VlcTableError::PrefixConflict {
                first: 0,
                second: 1,
            }
        );
    }

    #[test]
    fn supports_the_full_bitreader_width() {
        let entries = [VlcEntry::new(u32::MAX, 32, 9_u8)];
        let table = VlcTable::new(&entries).expect("32-bit code is valid");
        let mut reader = BitReader::new(&[0xff; 4]);
        assert_eq!(table.max_bit_len(), 32);
        assert_eq!(table.read(&mut reader), Ok(9));
        assert!(reader.is_empty());
    }
}
