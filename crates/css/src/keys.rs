use crate::{Key, SECTOR_SIZE, descramble, is_scrambled};

/// Key or range validation failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyError {
    /// Authentication variant exceeds 31.
    Variant,
    /// Key text is not ten hexadecimal digits.
    Encoding,
    /// Range is empty or overlaps another range.
    Range,
    /// Key cache is full.
    Full,
    /// No key covers this scrambled sector.
    Missing {
        /// Absolute logical sector address.
        lba: u64,
    },
    /// Read buffer does not contain whole sectors.
    Alignment,
    /// Sector address overflows.
    Address,
}

/// Parses a key in cipher byte order, without allocation.
/// # Errors
/// Returns [`KeyError::Encoding`] for invalid text.
pub fn parse_key(text: &str) -> Result<Key, KeyError> {
    if text.len() != 10 {
        return Err(KeyError::Encoding);
    }
    let mut key = [0; 5];
    for (i, pair) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let digit = |x: u8| match x {
            b'0'..=b'9' => Ok(x - b'0'),
            b'a'..=b'f' => Ok(x - b'a' + 10),
            b'A'..=b'F' => Ok(x - b'A' + 10),
            _ => Err(KeyError::Encoding),
        };
        key[i] = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    Ok(key)
}

/// A clear title key and the exact sector interval that uses it.
#[derive(Clone, Copy)]
pub struct KeyRange {
    /// Inclusive first LBA.
    pub start: u64,
    /// Exclusive end LBA.
    pub end: u64,
    /// Clear title key in cipher byte order.
    pub key: Key,
}

/// Fixed-capacity title-key cache. Keys never appear in Debug output.
pub struct KeyCache<const N: usize> {
    generation: u64,
    entries: [Option<KeyRange>; N],
}
impl<const N: usize> Default for KeyCache<N> {
    fn default() -> Self {
        Self::new(0)
    }
}
impl<const N: usize> core::fmt::Debug for KeyCache<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KeyCache")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}
impl<const N: usize> KeyCache<N> {
    /// Creates an empty cache for one media generation.
    #[must_use]
    pub const fn new(generation: u64) -> Self {
        Self {
            generation,
            entries: [None; N],
        }
    }
    /// Clears keys on a disc change or a drive reset, including the same generation.
    pub fn invalidate(&mut self, generation: u64) {
        self.entries.fill(None);
        self.generation = generation;
    }
    /// Returns the media generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
    /// Inserts a non-overlapping title-key interval for the current generation.
    /// # Errors
    /// Rejects empty, overlapping, or excess intervals.
    pub fn insert(&mut self, range: KeyRange) -> Result<(), KeyError> {
        if range.start >= range.end
            || self
                .entries
                .iter()
                .flatten()
                .any(|r| range.start < r.end && r.start < range.end)
        {
            return Err(KeyError::Range);
        }
        let slot = self
            .entries
            .iter_mut()
            .find(|r| r.is_none())
            .ok_or(KeyError::Full)?;
        *slot = Some(range);
        Ok(())
    }
    /// Finds a key for an absolute LBA in this generation.
    #[must_use]
    pub fn key(&self, lba: u64) -> Option<Key> {
        self.entries
            .iter()
            .flatten()
            .find(|r| r.start <= lba && lba < r.end)
            .map(|r| r.key)
    }
    /// Descrambles an exact read before any demux or navigation consumer.
    /// # Errors
    /// Rejects partial buffers, overflow, and uncovered scrambled sectors.
    /// A failed read must be discarded by the caller.
    pub fn decrypt(&self, first: u64, data: &mut [u8]) -> Result<(), KeyError> {
        if !data.len().is_multiple_of(SECTOR_SIZE) {
            return Err(KeyError::Alignment);
        }
        for (offset, sector) in data.as_chunks_mut::<SECTOR_SIZE>().0.iter_mut().enumerate() {
            let lba = first
                .checked_add(u64::try_from(offset).map_err(|_| KeyError::Address)?)
                .ok_or(KeyError::Address)?;
            if is_scrambled(sector) {
                descramble(sector, self.key(lba).ok_or(KeyError::Missing { lba })?);
            }
        }
        Ok(())
    }
    /// Reads supplied ranges: `START-END:KEY`, comma separated, end exclusive.
    /// # Errors
    /// Returns a key, number, overlap, or capacity error. Inserts are atomic.
    pub fn supply(&mut self, text: &str) -> Result<(), KeyError> {
        let mut entries = self.entries;
        for entry in text.split(',').filter(|s| !s.is_empty()) {
            let (range, key) = entry.split_once(':').ok_or(KeyError::Encoding)?;
            let (start, end) = range.split_once('-').ok_or(KeyError::Range)?;
            let range = KeyRange {
                start: start.parse().map_err(|_| KeyError::Range)?,
                end: end.parse().map_err(|_| KeyError::Range)?,
                key: parse_key(key)?,
            };
            if range.start >= range.end
                || entries
                    .iter()
                    .flatten()
                    .any(|r| range.start < r.end && r.start < range.end)
            {
                return Err(KeyError::Range);
            }
            *entries
                .iter_mut()
                .find(|r| r.is_none())
                .ok_or(KeyError::Full)? = Some(range);
        }
        self.entries = entries;
        Ok(())
    }
}
