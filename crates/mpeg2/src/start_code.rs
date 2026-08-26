/// One MPEG start code found in an elementary-stream byte sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StartCode {
    /// Offset of the first byte in the `00 00 01` prefix.
    pub prefix_offset: u64,
    /// Byte immediately following the prefix.
    pub code: u8,
    /// Offset of the first payload byte after the code.
    pub payload_offset: u64,
}

impl StartCode {
    /// Classifies the start-code byte.
    #[must_use]
    pub const fn kind(self) -> StartCodeKind {
        match self.code {
            0x00 => StartCodeKind::Picture,
            0x01..=0xaf => StartCodeKind::Slice,
            0xb2 => StartCodeKind::UserData,
            0xb3 => StartCodeKind::SequenceHeader,
            0xb4 => StartCodeKind::SequenceError,
            0xb5 => StartCodeKind::Extension,
            0xb7 => StartCodeKind::SequenceEnd,
            0xb8 => StartCodeKind::Group,
            code => StartCodeKind::Other(code),
        }
    }
}

/// Semantic category of an MPEG start-code byte.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartCodeKind {
    /// Picture header.
    Picture,
    /// Slice start code (`01` through `AF`).
    Slice,
    /// User data.
    UserData,
    /// Sequence header.
    SequenceHeader,
    /// Sequence error marker.
    SequenceError,
    /// Extension start code.
    Extension,
    /// Sequence end marker.
    SequenceEnd,
    /// Group-of-pictures header.
    Group,
    /// Reserved, system-layer, or otherwise unclassified code.
    Other(u8),
}

/// Streaming scanner for `00 00 01 xx` start codes.
#[derive(Clone, Copy, Debug, Default)]
pub struct StartCodeScanner {
    absolute_offset: u64,
    zero_count: u8,
    pending_prefix: Option<u64>,
}

impl StartCodeScanner {
    /// Creates a scanner at absolute input offset zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            absolute_offset: 0,
            zero_count: 0,
            pending_prefix: None,
        }
    }

    /// Absolute offset immediately following all pushed input.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.absolute_offset
    }

    /// Pushes a chunk and reports every complete start code in order.
    pub fn push(&mut self, bytes: &[u8], mut emit: impl FnMut(StartCode)) {
        for &byte in bytes {
            let offset = self.absolute_offset;
            self.absolute_offset += 1;

            if let Some(prefix_offset) = self.pending_prefix.take() {
                emit(StartCode {
                    prefix_offset,
                    code: byte,
                    payload_offset: offset + 1,
                });
                self.zero_count = 0;
                continue;
            }

            if byte == 0 {
                self.zero_count = self.zero_count.saturating_add(1);
            } else if byte == 1 && self.zero_count >= 2 {
                self.pending_prefix = Some(offset - 2);
                self.zero_count = 0;
            } else {
                self.zero_count = 0;
            }
        }
    }

    /// Offset of a prefix that ended at EOF before its code byte, if any.
    #[must_use]
    pub const fn truncated_prefix_offset(&self) -> Option<u64> {
        self.pending_prefix
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use super::{StartCode, StartCodeKind, StartCodeScanner};

    fn scan_in_chunks(input: &[u8], chunk_size: usize) -> Vec<StartCode> {
        let mut scanner = StartCodeScanner::new();
        let mut found = Vec::new();
        for chunk in input.chunks(chunk_size) {
            scanner.push(chunk, |code| found.push(code));
        }
        found
    }

    #[test]
    fn finds_and_classifies_start_codes() {
        let input = [0x55, 0, 0, 1, 0xb3, 9, 0, 0, 1, 0x00, 7];
        let found = scan_in_chunks(&input, input.len());
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].prefix_offset, 1);
        assert_eq!(found[0].payload_offset, 5);
        assert_eq!(found[0].kind(), StartCodeKind::SequenceHeader);
        assert_eq!(found[1].kind(), StartCodeKind::Picture);
    }

    #[test]
    fn result_is_independent_of_chunk_boundaries() {
        let input = [0, 0, 1, 0xb3, 1, 2, 0, 0, 0, 1, 0xb5, 0, 0, 1, 0x01];
        let expected = scan_in_chunks(&input, input.len());
        for chunk_size in 1..=input.len() {
            assert_eq!(scan_in_chunks(&input, chunk_size), expected);
        }
    }

    #[test]
    fn reports_prefix_missing_its_code_byte() {
        let mut scanner = StartCodeScanner::new();
        scanner.push(&[4, 0, 0, 1], |_| {});
        assert_eq!(scanner.truncated_prefix_offset(), Some(1));
    }
}
