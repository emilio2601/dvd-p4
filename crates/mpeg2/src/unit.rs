use alloc::vec::Vec;

use crate::{
    DecodeError, IncompleteError, LimitError, LimitKind, StartCode, StreamPosition, SyntaxContext,
};

/// One complete start-code unit borrowed from an assembler callback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StartCodeUnit<'a> {
    /// Start code that introduced this unit.
    pub start_code: StartCode,
    /// Bytes after the code byte and before the next start-code prefix.
    pub payload: &'a [u8],
}

/// Bounded incremental assembler for MPEG start-code units.
///
/// Input before the first start code is discarded. Completed units borrow the
/// assembler's reusable payload buffer and are valid only during the callback.
#[derive(Debug)]
pub struct StartCodeUnitAssembler {
    absolute_offset: u64,
    zero_count: u8,
    pending_prefix: Option<u64>,
    current_start_code: Option<StartCode>,
    payload: Vec<u8>,
    max_unit_bytes: usize,
}

impl StartCodeUnitAssembler {
    /// Creates an assembler with an explicit maximum payload length per unit.
    #[must_use]
    pub const fn new(max_unit_bytes: usize) -> Self {
        Self {
            absolute_offset: 0,
            zero_count: 0,
            pending_prefix: None,
            current_start_code: None,
            payload: Vec::new(),
            max_unit_bytes,
        }
    }

    /// Absolute offset immediately following all accepted input.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.absolute_offset
    }

    /// Configured maximum payload bytes retained for one unit.
    #[must_use]
    pub const fn max_unit_bytes(&self) -> usize {
        self.max_unit_bytes
    }

    /// Number of confirmed payload bytes currently retained.
    ///
    /// Up to two additional zero bytes can be held as a possible prefix.
    #[must_use]
    pub fn buffered_payload_len(&self) -> usize {
        self.payload.len()
    }

    /// Pushes arbitrary bytes and emits each unit closed by a following start code.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::Limit`] when a confirmed unit payload would exceed
    /// the configured maximum. The assembler must not be reused after an error.
    pub fn push(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(StartCodeUnit<'_>),
    ) -> Result<(), DecodeError> {
        self.push_with_boundary(bytes, |unit, _| emit(unit))
    }

    pub(crate) fn push_with_boundary(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(StartCodeUnit<'_>, StartCode),
    ) -> Result<(), DecodeError> {
        let mut remaining = bytes;
        while !remaining.is_empty() {
            let consumed = self.push_one_with_boundary(remaining, &mut emit)?;
            remaining = &remaining[consumed..];
        }
        Ok(())
    }

    /// Consumes through at most one completed unit boundary.
    pub(crate) fn push_one_with_boundary(
        &mut self,
        bytes: &[u8],
        mut emit: impl for<'unit> FnMut(StartCodeUnit<'unit>, StartCode),
    ) -> Result<usize, DecodeError> {
        if self.pending_prefix.is_none()
            && self.zero_count == 0
            && self.payload.is_empty()
            && let Some(start_code) = self.current_start_code
            && let Some((payload_end, consumed, next_code_byte)) = find_complete_start_code(bytes)
        {
            if payload_end > self.max_unit_bytes {
                return Err(LimitError {
                    position: StreamPosition::byte(
                        self.absolute_offset
                            .saturating_add(self.max_unit_bytes as u64),
                    ),
                    context: SyntaxContext::StartCodeUnit,
                    kind: LimitKind::UnitBytes {
                        limit: self.max_unit_bytes,
                        attempted: self.max_unit_bytes.saturating_add(1),
                    },
                }
                .into());
            }

            let prefix_offset = self.absolute_offset.saturating_add(payload_end as u64);
            let next_start_code = StartCode {
                prefix_offset,
                code: next_code_byte,
                payload_offset: prefix_offset.saturating_add(4),
            };
            emit(
                StartCodeUnit {
                    start_code,
                    payload: &bytes[..payload_end],
                },
                next_start_code,
            );
            self.absolute_offset = self.absolute_offset.saturating_add(consumed as u64);
            self.current_start_code = Some(next_start_code);
            return Ok(consumed);
        }

        let mut index = 0;
        while index < bytes.len() {
            if self.pending_prefix.is_none() && self.zero_count == 0 {
                let run = find_zero(&bytes[index..]);
                if run != 0 {
                    self.push_payload_bytes(&bytes[index..index + run], self.absolute_offset)?;
                    self.absolute_offset = self.absolute_offset.saturating_add(run as u64);
                    index += run;
                    if index == bytes.len() {
                        break;
                    }
                }
            }

            let byte = bytes[index];
            let offset = self.absolute_offset;
            self.absolute_offset = self.absolute_offset.saturating_add(1);
            index += 1;

            if let Some(prefix_offset) = self.pending_prefix.take() {
                let next_start_code = StartCode {
                    prefix_offset,
                    code: byte,
                    payload_offset: offset.saturating_add(1),
                };
                if let Some(start_code) = self.current_start_code {
                    emit(
                        StartCodeUnit {
                            start_code,
                            payload: &self.payload,
                        },
                        next_start_code,
                    );
                    self.payload.clear();
                }

                self.current_start_code = Some(next_start_code);
                self.zero_count = 0;
                return Ok(index);
            }

            if byte == 0 {
                if self.zero_count == 2 {
                    self.push_payload_byte(0, offset.saturating_sub(2))?;
                } else {
                    self.zero_count += 1;
                }
                continue;
            }

            if byte == 1 && self.zero_count == 2 {
                self.pending_prefix = Some(offset.saturating_sub(2));
                self.zero_count = 0;
                continue;
            }

            let first_zero_offset = offset.saturating_sub(u64::from(self.zero_count));
            for index in 0..self.zero_count {
                self.push_payload_byte(0, first_zero_offset.saturating_add(u64::from(index)))?;
            }
            self.zero_count = 0;
            self.push_payload_byte(byte, offset)?;
        }

        Ok(index)
    }

    /// Finishes the stream and emits its final complete unit.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::Incomplete`] if the stream ends after a complete
    /// `00 00 01` prefix but before its code byte, or [`DecodeError::Limit`] if
    /// trailing payload bytes exceed the configured maximum.
    pub fn finish(mut self, mut emit: impl FnMut(StartCodeUnit<'_>)) -> Result<(), DecodeError> {
        if let Some(prefix_offset) = self.pending_prefix {
            return Err(IncompleteError {
                position: StreamPosition::byte(prefix_offset.saturating_add(3)),
                context: SyntaxContext::StartCode,
                needed_bits: 8,
                remaining_bits: 0,
            }
            .into());
        }

        let first_zero_offset = self
            .absolute_offset
            .saturating_sub(u64::from(self.zero_count));
        for index in 0..self.zero_count {
            self.push_payload_byte(0, first_zero_offset.saturating_add(u64::from(index)))?;
        }

        if let Some(start_code) = self.current_start_code {
            emit(StartCodeUnit {
                start_code,
                payload: &self.payload,
            });
        }
        Ok(())
    }

    fn push_payload_byte(&mut self, byte: u8, byte_offset: u64) -> Result<(), DecodeError> {
        if self.current_start_code.is_none() {
            return Ok(());
        }

        let attempted = self.payload.len().saturating_add(1);
        if attempted > self.max_unit_bytes {
            return Err(LimitError {
                position: StreamPosition::byte(byte_offset),
                context: SyntaxContext::StartCodeUnit,
                kind: LimitKind::UnitBytes {
                    limit: self.max_unit_bytes,
                    attempted,
                },
            }
            .into());
        }
        self.payload.push(byte);
        Ok(())
    }

    fn push_payload_bytes(&mut self, bytes: &[u8], byte_offset: u64) -> Result<(), DecodeError> {
        if self.current_start_code.is_none() {
            return Ok(());
        }

        let attempted = self.payload.len().saturating_add(bytes.len());
        if attempted > self.max_unit_bytes {
            let accepted = self.max_unit_bytes.saturating_sub(self.payload.len());
            return Err(LimitError {
                position: StreamPosition::byte(byte_offset.saturating_add(accepted as u64)),
                context: SyntaxContext::StartCodeUnit,
                kind: LimitKind::UnitBytes {
                    limit: self.max_unit_bytes,
                    attempted: self.max_unit_bytes.saturating_add(1),
                },
            }
            .into());
        }
        self.payload.extend_from_slice(bytes);
        Ok(())
    }
}

#[inline]
fn find_zero(bytes: &[u8]) -> usize {
    let mut offset = 0;
    while offset + 16 <= bytes.len() {
        let first = word_at(bytes, offset);
        let second = word_at(bytes, offset + 4);
        let third = word_at(bytes, offset + 8);
        let fourth = word_at(bytes, offset + 12);
        if has_zero_byte(first)
            || has_zero_byte(second)
            || has_zero_byte(third)
            || has_zero_byte(fourth)
        {
            break;
        }
        offset += 16;
    }
    while offset + 4 <= bytes.len() {
        if has_zero_byte(word_at(bytes, offset)) {
            break;
        }
        offset += 4;
    }
    while offset < bytes.len() && bytes[offset] != 0 {
        offset += 1;
    }
    offset
}

fn find_complete_start_code(bytes: &[u8]) -> Option<(usize, usize, u8)> {
    let mut offset = 0;
    while offset < bytes.len() {
        offset += find_zero(&bytes[offset..]);
        if offset == bytes.len() {
            return None;
        }

        let zero_start = offset;
        while offset < bytes.len() && bytes[offset] == 0 {
            offset += 1;
        }
        if offset - zero_start >= 2 && bytes.get(offset) == Some(&1) {
            let &code = bytes.get(offset + 1)?;
            let payload_end = offset - 2;
            return Some((payload_end, offset + 2, code));
        }
        offset = offset.saturating_add(1);
    }
    None
}

#[allow(clippy::inline_always)]
#[inline(always)]
fn word_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[allow(clippy::inline_always)]
#[inline(always)]
const fn has_zero_byte(word: u32) -> bool {
    word.wrapping_sub(0x0101_0101) & !word & 0x8080_8080 != 0
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use crate::{
        DecodeError, IncompleteError, LimitError, LimitKind, StartCode, StreamPosition,
        SyntaxContext,
    };

    use super::{StartCodeUnit, StartCodeUnitAssembler};

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct OwnedUnit {
        start_code: StartCode,
        payload: Vec<u8>,
    }

    impl OwnedUnit {
        fn copy_from(unit: StartCodeUnit<'_>) -> Self {
            Self {
                start_code: unit.start_code,
                payload: unit.payload.to_vec(),
            }
        }
    }

    fn assemble(chunks: &[&[u8]], limit: usize) -> Result<Vec<OwnedUnit>, DecodeError> {
        let mut assembler = StartCodeUnitAssembler::new(limit);
        let mut units = Vec::new();
        for chunk in chunks {
            assembler.push(chunk, |unit| units.push(OwnedUnit::copy_from(unit)))?;
        }
        assembler.finish(|unit| units.push(OwnedUnit::copy_from(unit)))?;
        Ok(units)
    }

    #[test]
    fn assembles_units_and_reuses_extra_zero_as_payload() {
        const INPUT: &[u8] = &[
            0x77, 0, 0, 1, 0xb3, 0xaa, 0, 0, 0, 1, 0xb5, 0x10, 0, 0, 1, 0xb7,
        ];
        let units = assemble(&[INPUT], 8).expect("fixture is valid");
        assert_eq!(units.len(), 3);
        assert_eq!(units[0].start_code.prefix_offset, 1);
        assert_eq!(units[0].payload, [0xaa, 0]);
        assert_eq!(units[1].start_code.prefix_offset, 7);
        assert_eq!(units[1].payload, [0x10]);
        assert_eq!(units[2].start_code.code, 0xb7);
        assert!(units[2].payload.is_empty());
    }

    #[test]
    fn output_is_invariant_at_every_single_chunk_boundary() {
        const INPUT: &[u8] = &[
            0, 0, 1, 0xb3, 0x2d, 0, 0, 1, 0xb5, 0x1f, 0, 0, 0, 1, 0x00, 0x80,
        ];
        let expected = assemble(&[INPUT], 32).expect("fixture is valid");

        for split in 0..=INPUT.len() {
            let actual = assemble(&[&INPUT[..split], &INPUT[split..]], 32)
                .expect("chunking cannot change validity");
            assert_eq!(actual, expected, "split at byte {split}");
        }

        let byte_chunks: Vec<&[u8]> = INPUT.chunks(1).collect();
        assert_eq!(
            assemble(&byte_chunks, 32).expect("fixture is valid"),
            expected
        );
    }

    #[test]
    fn rejects_payload_at_the_first_byte_above_the_limit() {
        const INPUT: &[u8] = &[0, 0, 1, 0xb2, 1, 2, 3, 4];
        assert_eq!(
            assemble(&[INPUT], 3),
            Err(DecodeError::Limit(LimitError {
                position: StreamPosition::byte(7),
                context: SyntaxContext::StartCodeUnit,
                kind: LimitKind::UnitBytes {
                    limit: 3,
                    attempted: 4,
                },
            }))
        );
    }

    #[test]
    fn prefix_bytes_do_not_count_against_the_payload_limit() {
        const INPUT: &[u8] = &[0, 0, 1, 0xb3, 0xaa, 0, 0, 1, 0xb7];
        let units = assemble(&[INPUT], 1).expect("prefix is not payload");
        assert_eq!(units[0].payload, [0xaa]);
        assert!(units[1].payload.is_empty());
    }

    #[test]
    fn reports_a_prefix_missing_its_code_byte() {
        const INPUT: &[u8] = &[0, 0, 1, 0xb3, 0xaa, 0, 0, 1];
        assert_eq!(
            assemble(&[INPUT], 8),
            Err(DecodeError::Incomplete(IncompleteError {
                position: StreamPosition::byte(8),
                context: SyntaxContext::StartCode,
                needed_bits: 8,
                remaining_bits: 0,
            }))
        );
    }
}
