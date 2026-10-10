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
    payload_len: usize,
    retain_current: bool,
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
            payload_len: 0,
            retain_current: true,
            max_unit_bytes,
        }
    }

    /// Absolute offset immediately following all accepted input.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.absolute_offset
    }

    pub(crate) fn holds_slice(&self) -> bool {
        self.pending_prefix.is_none()
            && self
                .current_start_code
                .is_some_and(|code| (1..=0xaf).contains(&code.code))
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
        self.payload_len
    }

    pub(crate) fn storage_address_and_capacity(&self) -> (usize, usize) {
        (self.payload.as_ptr() as usize, self.payload.capacity())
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

    /// Emits all units but retains payload bytes only for selected start codes.
    /// Unit limits and stream positions are checked for every code.
    ///
    /// # Errors
    ///
    /// Returns the same stream and payload-limit errors as [`Self::push`].
    pub fn push_selected(
        &mut self,
        bytes: &[u8],
        mut retain: impl FnMut(u8) -> bool,
        mut emit: impl FnMut(StartCodeUnit<'_>),
    ) -> Result<(), DecodeError> {
        self.push_selected_with_start_codes(bytes, &mut retain, &mut emit, |_| {})
    }

    /// Emits selected units and reports each start code when its code byte
    /// arrives, including a code split across input chunks.
    ///
    /// # Errors
    ///
    /// Returns the same stream and payload-limit errors as [`Self::push`].
    pub fn push_selected_with_start_codes(
        &mut self,
        bytes: &[u8],
        mut retain: impl FnMut(u8) -> bool,
        mut emit: impl FnMut(StartCodeUnit<'_>),
        mut start_code: impl FnMut(StartCode),
    ) -> Result<(), DecodeError> {
        let mut remaining = bytes;
        while !remaining.is_empty() {
            let consumed = self.push_one_selected(
                remaining,
                &mut retain,
                &mut |unit, _| emit(unit),
                &mut start_code,
            )?;
            remaining = &remaining[consumed..];
        }
        Ok(())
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
        self.push_one_selected(bytes, &mut |_| true, &mut emit, &mut |_| {})
    }

    #[allow(clippy::too_many_lines)] // The shared start-code state stays in one scan loop.
    fn push_one_selected(
        &mut self,
        bytes: &[u8],
        retain: &mut impl FnMut(u8) -> bool,
        emit: &mut impl for<'unit> FnMut(StartCodeUnit<'unit>, StartCode),
        observe: &mut impl FnMut(StartCode),
    ) -> Result<usize, DecodeError> {
        if self.pending_prefix.is_none()
            && self.zero_count == 0
            && self.payload.is_empty()
            && let Some(start_code) = self.current_start_code
        {
            if let Some((payload_end, consumed, next_code_byte)) = find_complete_start_code(bytes) {
                if self.payload_len.saturating_add(payload_end) > self.max_unit_bytes {
                    return Err(LimitError {
                        position: StreamPosition::byte(self.absolute_offset.saturating_add(
                            self.max_unit_bytes.saturating_sub(self.payload_len) as u64,
                        )),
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
                observe(next_start_code);
                emit(
                    StartCodeUnit {
                        start_code,
                        payload: if self.retain_current {
                            &bytes[..payload_end]
                        } else {
                            &[]
                        },
                    },
                    next_start_code,
                );
                self.absolute_offset = self.absolute_offset.saturating_add(consumed as u64);
                self.current_start_code = Some(next_start_code);
                self.payload_len = 0;
                self.retain_current = retain(next_code_byte);
                return Ok(consumed);
            }

            // The scan found no complete code. Only a trailing zero run or
            // an unfinished 00 00 01 prefix can cross this input boundary.
            let mut suffix_start = bytes.len();
            if bytes.last() == Some(&1) {
                while suffix_start > 1 && bytes[suffix_start - 2] == 0 {
                    suffix_start -= 1;
                }
                if bytes.len() - suffix_start >= 2 {
                    let prefix_start = bytes.len() - 3;
                    self.push_payload_bytes(&bytes[..prefix_start], self.absolute_offset)?;
                    self.pending_prefix =
                        Some(self.absolute_offset.saturating_add(prefix_start as u64));
                    self.absolute_offset = self.absolute_offset.saturating_add(bytes.len() as u64);
                    return Ok(bytes.len());
                }
            }
            suffix_start = bytes.len();
            while suffix_start > 0 && bytes[suffix_start - 1] == 0 {
                suffix_start -= 1;
            }
            let held_zeros = (bytes.len() - suffix_start).min(2);
            let confirmed_end = bytes.len() - held_zeros;
            self.push_payload_bytes(&bytes[..confirmed_end], self.absolute_offset)?;
            self.zero_count = u8::try_from(held_zeros).expect("held zero run is at most two");
            self.absolute_offset = self.absolute_offset.saturating_add(bytes.len() as u64);
            return Ok(bytes.len());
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
                observe(next_start_code);
                if let Some(start_code) = self.current_start_code {
                    emit(
                        StartCodeUnit {
                            start_code,
                            payload: &self.payload,
                        },
                        next_start_code,
                    );
                    self.payload.clear();
                    self.payload_len = 0;
                }

                self.current_start_code = Some(next_start_code);
                self.retain_current = retain(byte);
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
    pub fn finish(mut self, emit: impl FnMut(StartCodeUnit<'_>)) -> Result<(), DecodeError> {
        self.finish_unit(emit)
    }

    /// Closes a container-confirmed unit boundary without changing byte offsets.
    pub(crate) fn finish_unit(
        &mut self,
        mut emit: impl FnMut(StartCodeUnit<'_>),
    ) -> Result<(), DecodeError> {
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

        self.zero_count = 0;
        if let Some(start_code) = self.current_start_code.take() {
            emit(StartCodeUnit {
                start_code,
                payload: &self.payload,
            });
        }
        self.payload.clear();
        self.payload_len = 0;
        Ok(())
    }

    fn push_payload_byte(&mut self, byte: u8, byte_offset: u64) -> Result<(), DecodeError> {
        if self.current_start_code.is_none() {
            return Ok(());
        }

        let attempted = self.payload_len.saturating_add(1);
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
        self.payload_len = attempted;
        if self.retain_current {
            self.payload.push(byte);
        }
        Ok(())
    }

    fn push_payload_bytes(&mut self, bytes: &[u8], byte_offset: u64) -> Result<(), DecodeError> {
        if self.current_start_code.is_none() {
            return Ok(());
        }

        let attempted = self.payload_len.saturating_add(bytes.len());
        if attempted > self.max_unit_bytes {
            let accepted = self.max_unit_bytes.saturating_sub(self.payload_len);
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
        self.payload_len = attempted;
        if self.retain_current {
            self.payload.extend_from_slice(bytes);
        }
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
    fn selected_payload_survives_every_split_without_retaining_slices() {
        const INPUT: &[u8] = &[
            0, 0, 1, 1, 0xaa, 0xbb, 0, 0, 1, 0xb2, 0x43, 0x43, 0, 0, 1, 0,
        ];
        for split in 0..=INPUT.len() {
            let mut assembler = StartCodeUnitAssembler::new(8);
            let mut units = Vec::new();
            assembler
                .push_selected(
                    &INPUT[..split],
                    |code| code == 0xb2,
                    |unit| {
                        units.push(OwnedUnit::copy_from(unit));
                    },
                )
                .unwrap();
            assembler
                .push_selected(
                    &INPUT[split..],
                    |code| code == 0xb2,
                    |unit| {
                        units.push(OwnedUnit::copy_from(unit));
                    },
                )
                .unwrap();
            assembler
                .finish(|unit| units.push(OwnedUnit::copy_from(unit)))
                .unwrap();
            assert_eq!(units.len(), 3);
            assert_eq!(units[0].start_code.prefix_offset, 0);
            assert!(units[0].payload.is_empty());
            assert_eq!(units[1].start_code.prefix_offset, 6);
            assert_eq!(units[1].payload, [0x43, 0x43]);
            assert!(units[2].payload.is_empty());
        }
    }

    #[test]
    fn long_skipped_unit_keeps_a_prefix_split_across_chunks() {
        let mut input = Vec::new();
        input.extend_from_slice(&[0, 0, 1, 1]);
        input.extend(core::iter::repeat_n(0x55, 200));
        input.extend_from_slice(&[0, 0, 0, 1, 0xb2]);
        input.extend(core::iter::repeat_n(0x43, 32));
        input.extend_from_slice(&[0, 0, 1, 0]);

        for split in 0..=input.len() {
            let mut assembler = StartCodeUnitAssembler::new(256);
            let mut units = Vec::new();
            for chunk in [&input[..split], &input[split..]] {
                assembler
                    .push_selected(
                        chunk,
                        |code| code == 0xb2,
                        |unit| {
                            units.push(OwnedUnit::copy_from(unit));
                        },
                    )
                    .unwrap();
            }
            assembler
                .finish(|unit| units.push(OwnedUnit::copy_from(unit)))
                .unwrap();
            assert_eq!(units.len(), 3, "split at byte {split}");
            assert!(units[0].payload.is_empty(), "split at byte {split}");
            assert_eq!(units[1].start_code.prefix_offset, 205);
            assert_eq!(units[1].payload, [0x43; 32]);
        }
    }

    #[test]
    fn selected_payload_checks_limits_for_skipped_units() {
        let mut assembler = StartCodeUnitAssembler::new(2);
        let error = assembler
            .push_selected(&[0, 0, 1, 1, 0xaa, 0xbb, 0xcc], |_| false, |_| {})
            .unwrap_err();
        assert!(matches!(error, DecodeError::Limit(_)));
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
