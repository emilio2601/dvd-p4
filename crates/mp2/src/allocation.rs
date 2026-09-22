//! Compact rules for ISO/IEC 11172-3:1993 Tables B.2a..d and B.4.
use crate::FrameHeader;

pub(crate) struct Allocation {
    pub limit: usize,
    low_rate: bool,
}

impl Allocation {
    pub fn new(header: FrameHeader) -> Self {
        let per_channel = header.bit_rate_bps / if header.mode.channels() == 1 { 1 } else { 2 };
        let low_rate = per_channel <= 48_000;
        let limit = if low_rate {
            if header.sample_rate_hz == 32_000 {
                12
            } else {
                8
            }
        } else if header.sample_rate_hz == 48_000 || per_channel <= 80_000 {
            27
        } else {
            30
        };
        Self { limit, low_rate }
    }

    pub fn width(&self, band: usize) -> usize {
        if self.low_rate {
            if band < 2 { 4 } else { 3 }
        } else if band < 11 {
            4
        } else if band < 23 {
            3
        } else {
            2
        }
    }

    pub fn levels(&self, band: usize, code: u32) -> u32 {
        if code == 0 {
            return 0;
        }
        if self.low_rate {
            match code {
                1 => 3,
                2 => 5,
                3 => 9,
                _ => (1 << code) - 1,
            }
        } else if band < 3 {
            (1 << (code + 1)) - 1
        } else if code == (1 << self.width(band)) - 1 {
            65_535
        } else {
            match code {
                1 => 3,
                2 => 5,
                3 => 7,
                4 => 9,
                _ => (1 << (code - 1)) - 1,
            }
        }
    }
}
