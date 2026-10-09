//! Study §§4.1–4.2, 4.7. Byte clocks are derived from eight bit transitions.
use crate::Key;

pub(crate) struct Stream {
    a: u32,
    b: u32,
    carry: u16,
    invert_a: u8,
    invert_b: u8,
}
impl Stream {
    pub(crate) fn new(key: Key, invert_a: bool, invert_b: bool) -> Self {
        let low = u32::from(key[2]) | u32::from(key[3]) << 8 | u32::from(key[4]) << 16;
        Self {
            a: u32::from(key[0]) | 0x100 | u32::from(key[1]) << 9,
            b: (low & 7) | 8 | ((low & !7) << 1),
            carry: 0,
            invert_a: if invert_a { 255 } else { 0 },
            invert_b: if invert_b { 255 } else { 0 },
        }
    }
    pub(crate) fn next(&mut self) -> u8 {
        // Study figure 10, composed for eight clocks. For A, feedback
        // reaches tap 2 after three clocks; the two shifts solve that chain.
        // B's lowest tap is 12, so no feedback recurs within eight clocks.
        let source_a = ((self.a >> 9) ^ (self.a << 5)).to_le_bytes()[0];
        let feedback_a = source_a ^ (source_a >> 3) ^ (source_a >> 6);
        let feedback_b =
            ((self.b >> 5) ^ (self.b >> 13) ^ (self.b >> 14) ^ (self.b >> 17)).to_le_bytes()[0];
        self.a = ((self.a << 8) | u32::from(feedback_a)) & 0x1ffff;
        self.b = ((self.b << 8) | u32::from(feedback_b)) & 0x01ff_ffff;
        let a = feedback_a.reverse_bits();
        let b = feedback_b.reverse_bits();
        let sum = u16::from(a ^ self.invert_a) + u16::from(b ^ self.invert_b) + self.carry;
        self.carry = sum >> 8;
        sum.to_le_bytes()[0]
    }
}

// Boolean polynomial coefficients independently derived from Study figures
// 17–20 with the GF(2) subset transform. No implementation tables are inputs.
const A: [(u8, u8); 22] = [
    (0, 0x33),
    (1, 0x40),
    (2, 8),
    (3, 0x5d),
    (4, 0x50),
    (8, 0x0d),
    (0x10, 0xe0),
    (0x13, 0xc0),
    (0x14, 0xc0),
    (0x20, 0x64),
    (0x23, 0xc0),
    (0x24, 0xc0),
    (0x30, 0x6e),
    (0x33, 0xcc),
    (0x34, 0xc0),
    (0x38, 0x0c),
    (0x40, 0x0e),
    (0x43, 0x0c),
    (0x48, 0x0c),
    (0x80, 0x60),
    (0x83, 0xc0),
    (0x84, 0xc0),
];
const B: [(u8, u8); 14] = [
    (0, 0xc4),
    (1, 9),
    (2, 10),
    (3, 12),
    (4, 12),
    (5, 8),
    (6, 8),
    (7, 8),
    (8, 8),
    (0x10, 0xd0),
    (0x20, 0xe0),
    (0x30, 0xc0),
    (0x40, 0xc0),
    (0x80, 0x80),
];
const C: [(u8, u8); 14] = [
    (0, 0xc4),
    (1, 0xe0),
    (2, 0xd0),
    (3, 0xc0),
    (4, 10),
    (8, 9),
    (12, 12),
    (0x10, 0x80),
    (0x20, 0xc0),
    (0x40, 8),
    (0x80, 12),
    (0x84, 8),
    (0x88, 8),
    (0x8c, 8),
];
const fn polynomial(x: u8, terms: &[(u8, u8)]) -> u8 {
    let mut y = 0;
    let mut i = 0;
    while i < terms.len() {
        if x & terms[i].0 == terms[i].0 {
            y ^= terms[i].1;
        }
        i += 1;
    }
    y
}
const fn table(terms: &[(u8, u8)]) -> [u8; 256] {
    let mut result = [0; 256];
    let mut x = 0_u8;
    loop {
        result[x as usize] = polynomial(x, terms);
        if x == 255 {
            break;
        }
        x += 1;
    }
    result
}
const SUBSTITUTION: [u8; 256] = table(&A);
const AUTH_B: [u8; 256] = table(&B);
const AUTH_C: [u8; 256] = table(&C);
pub(crate) fn substitute(x: u8) -> u8 {
    SUBSTITUTION[usize::from(x)]
}
pub(crate) fn auth_b(x: u8) -> u8 {
    AUTH_B[usize::from(x)]
}
pub(crate) fn auth_c(x: u8) -> u8 {
    AUTH_C[usize::from(x)]
}
pub(crate) fn auth_d(x: u8) -> u8 {
    x ^ (x >> 1) ^ ((x & 1) << 7)
}
