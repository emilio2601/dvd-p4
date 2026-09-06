//! Checked, allocation-free variable-length-code lookup.

use crate::BitReader;

const SECONDARY_LOOKUP_BITS: u8 = 6;
const NO_SECONDARY_PAGE: u8 = u8::MAX;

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

/// Compact primary-prefix lookup with the checked scalar table as fallback.
///
/// An empty slot delegates to [`VlcTable::read`], covering long, invalid, and
/// truncated prefixes without duplicating its error semantics. Filled slots
/// contain the decoded value and its actual code length directly.
#[derive(Debug)]
pub(crate) struct VlcLookup<'a, T, const N: usize> {
    table: VlcTable<'a, T>,
    primary_bits: u8,
    slots: [Option<VlcMatch<T>>; N],
}

/// Primary-prefix lookup with compact secondary pages for longer codes.
///
/// Each unresolved primary prefix owns one 64-entry page covering up to six
/// additional bits. Invalid and truncated inputs retain the scalar table's
/// exact error semantics through the fallback path.
#[derive(Debug)]
pub(crate) struct TwoLevelVlcLookup<'a, T, const N: usize, const PAGES: usize> {
    table: VlcTable<'a, T>,
    primary_bits: u8,
    primary_slots: [Option<VlcMatch<T>>; N],
    secondary_page_by_primary: [u8; N],
    secondary_pages: [[Option<VlcMatch<T>>; 64]; PAGES],
}

#[derive(Clone, Copy, Debug)]
struct VlcMatch<T> {
    bit_len: u8,
    value: T,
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
    #[cfg_attr(target_os = "espidf", allow(unsafe_code))]
    #[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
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

impl<'a, T: Copy> VlcLookup<'a, T, 1> {
    /// Builds a compact lookup whose array size must equal `2^primary_bits`.
    ///
    /// Entries longer than the primary width deliberately leave their slots
    /// empty so reads fall back to the scalar table.
    pub(crate) const fn new<const N: usize>(
        table: VlcTable<'a, T>,
        primary_bits: u8,
    ) -> Option<VlcLookup<'a, T, N>> {
        if primary_bits == 0 || primary_bits > 16 || N != 1_usize << primary_bits {
            return None;
        }

        let mut slots = [None; N];
        let mut entry_index = 0_usize;
        while entry_index < table.entries.len() {
            let entry = &table.entries[entry_index];
            if entry.bit_len <= primary_bits {
                let suffix_bits = primary_bits - entry.bit_len;
                let first = (entry.code as usize) << suffix_bits;
                let end = first + (1_usize << suffix_bits);
                let mut slot = first;
                while slot < end {
                    if slots[slot].is_some() {
                        return None;
                    }
                    slots[slot] = Some(VlcMatch {
                        bit_len: entry.bit_len,
                        value: entry.value,
                    });
                    slot += 1;
                }
            }
            entry_index += 1;
        }

        Some(VlcLookup {
            table,
            primary_bits,
            slots,
        })
    }
}

impl<'a, T: Copy> TwoLevelVlcLookup<'a, T, 1, 1> {
    /// Builds a primary lookup plus the requested number of secondary pages.
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) const fn new<const N: usize, const PAGES: usize>(
        table: VlcTable<'a, T>,
        primary_bits: u8,
    ) -> Option<TwoLevelVlcLookup<'a, T, N, PAGES>> {
        if primary_bits == 0
            || primary_bits > 10
            || N != 1_usize << primary_bits
            || PAGES == 0
            || PAGES >= 255
            || table.max_bit_len > primary_bits + SECONDARY_LOOKUP_BITS
        {
            return None;
        }

        let mut primary_slots = [None; N];
        let mut secondary_page_by_primary = [NO_SECONDARY_PAGE; N];
        let mut secondary_pages = [[None; 64]; PAGES];
        let mut page_count = 0_usize;
        let mut entry_index = 0_usize;
        while entry_index < table.entries.len() {
            let entry = &table.entries[entry_index];
            if entry.bit_len <= primary_bits {
                let suffix_bits = primary_bits - entry.bit_len;
                let first = (entry.code as usize) << suffix_bits;
                let end = first + (1_usize << suffix_bits);
                let mut slot = first;
                while slot < end {
                    if primary_slots[slot].is_some() {
                        return None;
                    }
                    primary_slots[slot] = Some(VlcMatch {
                        bit_len: entry.bit_len,
                        value: entry.value,
                    });
                    slot += 1;
                }
            } else {
                let primary = (entry.code >> (entry.bit_len - primary_bits)) as usize;
                let page = if secondary_page_by_primary[primary] == NO_SECONDARY_PAGE {
                    if page_count == PAGES {
                        return None;
                    }
                    secondary_page_by_primary[primary] = page_count as u8;
                    page_count += 1;
                    page_count - 1
                } else {
                    secondary_page_by_primary[primary] as usize
                };
                let suffix_len = entry.bit_len - primary_bits;
                let suffix_mask = (1_u32 << suffix_len) - 1;
                let suffix = (entry.code & suffix_mask) as usize;
                let expansion_bits = SECONDARY_LOOKUP_BITS - suffix_len;
                let first = suffix << expansion_bits;
                let end = first + (1_usize << expansion_bits);
                let mut slot = first;
                while slot < end {
                    if secondary_pages[page][slot].is_some() {
                        return None;
                    }
                    secondary_pages[page][slot] = Some(VlcMatch {
                        bit_len: entry.bit_len,
                        value: entry.value,
                    });
                    slot += 1;
                }
            }
            entry_index += 1;
        }

        Some(TwoLevelVlcLookup {
            table,
            primary_bits,
            primary_slots,
            secondary_page_by_primary,
            secondary_pages,
        })
    }
}

impl<T: Copy, const N: usize> VlcLookup<'_, T, N> {
    /// Returns a primary-table match from an already validated sixteen-bit
    /// window without advancing the reader.
    ///
    /// The ESP32-P4 motion path uses this to consume a VLC, sign, and residual
    /// from one shared lookahead. Empty primary entries retain the checked
    /// general fallback.
    #[cfg(target_os = "espidf")]
    #[inline(always)]
    pub(crate) fn peek_primary_u16(&self, window: u16) -> Option<(T, u8)> {
        let prefix = usize::from(window >> (16 - self.primary_bits));
        self.slots[prefix].map(|matched| (matched.value, matched.bit_len))
    }

    /// Reads through the compact primary table, falling back to the scalar
    /// implementation whenever the prefix is incomplete or needs more bits.
    #[inline]
    #[cfg_attr(target_os = "espidf", allow(unsafe_code))]
    #[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
    pub(crate) fn read(&self, reader: &mut BitReader<'_>) -> Result<T, VlcReadError> {
        #[cfg(target_os = "espidf")]
        if reader.remaining() >= 16 {
            let window = reader.peek_u16_validated();
            let prefix = usize::from(window >> (16 - self.primary_bits));
            if let Some(matched) = self.slots[prefix] {
                reader.advance_validated(matched.bit_len);
                return Ok(matched.value);
            }
            return self.table.read(reader);
        }
        if reader.remaining() >= usize::from(self.primary_bits) {
            let prefix = reader
                .peek_bits(self.primary_bits)
                .expect("remaining bits cover the primary VLC prefix");
            let matched = self.slots[usize::try_from(prefix).expect("a VLC prefix fits usize")];
            if let Some(matched) = matched {
                reader.advance_validated(matched.bit_len);
                return Ok(matched.value);
            }
        }
        self.table.read(reader)
    }
}

impl<T: Copy, const N: usize, const PAGES: usize> TwoLevelVlcLookup<'_, T, N, PAGES> {
    /// Reads through the primary table and then a compact secondary page.
    #[inline]
    pub(crate) fn read(&self, reader: &mut BitReader<'_>) -> Result<T, VlcReadError> {
        if reader.remaining() >= usize::from(self.primary_bits) {
            let primary = reader
                .peek_bits(self.primary_bits)
                .expect("remaining bits cover the primary VLC prefix")
                as usize;
            if let Some(matched) = self.primary_slots[primary] {
                reader.advance_validated(matched.bit_len);
                return Ok(matched.value);
            }

            let page = self.secondary_page_by_primary[primary];
            let secondary_width = self.primary_bits + SECONDARY_LOOKUP_BITS;
            if page != NO_SECONDARY_PAGE && reader.remaining() >= usize::from(secondary_width) {
                let suffix_mask = (1_u32 << SECONDARY_LOOKUP_BITS) - 1;
                let suffix = reader
                    .peek_bits(secondary_width)
                    .expect("remaining bits cover the secondary VLC prefix")
                    & suffix_mask;
                if let Some(matched) = self.secondary_pages[usize::from(page)][suffix as usize] {
                    reader.advance_validated(matched.bit_len);
                    return Ok(matched.value);
                }
            }
        }
        self.table.read(reader)
    }

    /// Reads a ten-bit primary plus six-bit secondary lookup from one window.
    ///
    /// Inputs shorter than sixteen bits retain the general lookup's exact
    /// truncation and invalid-code behavior.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn read_10_6(&self, reader: &mut BitReader<'_>) -> Result<T, VlcReadError> {
        debug_assert_eq!(self.primary_bits, 10);
        debug_assert_eq!(N, 1024);
        if reader.remaining() >= 16 {
            let window = reader.peek_u16_validated();
            let primary = usize::from(window >> SECONDARY_LOOKUP_BITS);
            if let Some(matched) = self.primary_slots[primary] {
                reader.advance_validated(matched.bit_len);
                return Ok(matched.value);
            }

            let page = self.secondary_page_by_primary[primary];
            if page != NO_SECONDARY_PAGE
                && let Some(matched) = self.secondary_pages[usize::from(page)]
                    [usize::from(window & ((1_u16 << SECONDARY_LOOKUP_BITS) - 1))]
            {
                reader.advance_validated(matched.bit_len);
                return Ok(matched.value);
            }
        }
        self.read(reader)
    }
}

#[cfg(test)]
pub(crate) fn assert_lookup_matches_scalar<T, const N: usize>(
    lookup: &VlcLookup<'_, T, N>,
    table: VlcTable<'_, T>,
) where
    T: Copy + core::fmt::Debug + PartialEq,
{
    for prefix in 0..N {
        let prefix = u16::try_from(prefix).expect("lookup prefixes fit sixteen bits");
        let word = prefix << (16 - lookup.primary_bits);
        let bytes = word.to_be_bytes();
        let mut scalar = BitReader::new(&bytes);
        let mut compact = scalar;
        assert_eq!(lookup.read(&mut compact), table.read(&mut scalar));
        assert_eq!(compact.position(), scalar.position());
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
    use super::{TwoLevelVlcLookup, VlcEntry, VlcLookup, VlcReadError, VlcTable, VlcTableError};
    use crate::BitReader;

    const ENTRIES: &[VlcEntry<char>] = &[
        VlcEntry::new(0b0, 1, 'a'),
        VlcEntry::new(0b10, 2, 'b'),
        VlcEntry::new(0b110, 3, 'c'),
    ];

    const LONG_ENTRIES: &[VlcEntry<char>] = &[
        VlcEntry::new(0b0, 1, 'a'),
        VlcEntry::new(0b10, 2, 'b'),
        VlcEntry::new(0b11_0000, 6, 'c'),
        VlcEntry::new(0b1100_0111, 8, 'd'),
        VlcEntry::new(0b1111_1111, 8, 'e'),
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

    #[test]
    fn compact_lookup_matches_scalar_results_and_reader_positions() {
        let table = VlcTable::new(ENTRIES).expect("test table is prefix-free");
        let lookup = VlcLookup::new::<8>(table, 3).expect("three primary bits need eight slots");

        for byte in 0_u8..=u8::MAX {
            for position in 0_u8..=8 {
                let bytes = [byte];
                let mut scalar = BitReader::new(&bytes);
                let mut compact = scalar;
                scalar
                    .skip_bits(position)
                    .expect("test position fits one byte");
                compact
                    .skip_bits(position)
                    .expect("test position fits one byte");

                assert_eq!(lookup.read(&mut compact), table.read(&mut scalar));
                assert_eq!(compact.position(), scalar.position());
            }
        }
    }

    #[test]
    fn two_level_lookup_matches_scalar_at_every_alignment() {
        let table = VlcTable::new(LONG_ENTRIES).expect("test table is prefix-free");
        let lookup = TwoLevelVlcLookup::new::<4, 1>(table, 2)
            .expect("the long codes share one secondary page");

        for word in 0_u16..=u16::MAX {
            let bytes = word.to_be_bytes();
            for position in 0_u8..=16 {
                let mut scalar = BitReader::new(&bytes);
                let mut compact = scalar;
                scalar
                    .skip_bits(position)
                    .expect("test position fits two bytes");
                compact
                    .skip_bits(position)
                    .expect("test position fits two bytes");

                assert_eq!(lookup.read(&mut compact), table.read(&mut scalar));
                assert_eq!(compact.position(), scalar.position());
            }
        }
    }
}
