// Test-only packing. Callers supply independent literal syntax and expected values.
#![allow(dead_code)] // Each integration test uses only the operations it needs.

#[derive(Debug, Default)]
pub struct FixtureBits {
    pub bytes: Vec<u8>,
    pub bit_len: usize,
}

impl FixtureBits {
    pub fn push(&mut self, value: u32, width: u8) {
        for shift in (0..width).rev() {
            if self.bit_len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value & (1 << shift) != 0 {
                self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
            }
            self.bit_len += 1;
        }
    }

    pub fn push_checked(&mut self, value: u32, width: u8) {
        assert!(width <= 32);
        if width < 32 {
            assert!(value < (1_u32 << width));
        }
        self.push(value, width);
    }

    pub fn finish_padded(self) -> Vec<u8> {
        self.bytes
    }

    pub fn finish_aligned(self) -> Vec<u8> {
        assert!(self.bit_len.is_multiple_of(8));
        self.bytes
    }
}
