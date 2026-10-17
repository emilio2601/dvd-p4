//! Literal H.262 (02/2000), 6.2.2–6.2.3 headers for semantic fixtures.
//! Syntax tests supply their own malformed fields; no production tables are used.
use super::fixture_bits::FixtureBits;

pub fn sequence_header(width: u16, height: u16) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(u32::from(width), 12);
    bits.push_checked(u32::from(height), 12);
    bits.push(1, 4); // square samples
    bits.push(3, 4); // 25 Hz
    bits.push(1_000, 18);
    bits.push(1, 1); // marker
    bits.push(112, 10); // VBV size
    bits.push(0, 3); // constrained flag, default quantizer matrices
    bits.finish_padded()
}

pub fn sequence_extension(progressive: bool, low_delay: bool) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(1, 4);
    bits.push(0x48, 8); // Main Profile/Main Level
    bits.push(u32::from(progressive), 1);
    bits.push(1, 2); // 4:2:0
    bits.push(0, 16); // size and bit-rate extensions
    bits.push(1, 1); // marker
    bits.push(0, 8); // VBV extension
    bits.push(u32::from(low_delay), 1);
    bits.push(0, 7); // frame-rate extensions
    bits.finish_padded()
}

pub fn picture_header(temporal_reference: u16, coding_type: u32) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(u32::from(temporal_reference), 10);
    bits.push_checked(coding_type, 3);
    bits.push(0xffff, 16);
    for _ in 1..coding_type {
        bits.push(0, 1); // full_pel_vector
        bits.push(7, 3); // compatibility f_code
    }
    bits.push(0, 1); // extra_bit_picture
    bits.finish_padded()
}

/// Flags in wire order: top field, frame DCT, concealment, scale type,
/// intra VLC, alternate scan, repeat first field, chroma 420, progressive.
pub fn coding_extension(f_codes: [u32; 4], structure: u32, flags: [bool; 9]) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(8, 4);
    for code in f_codes {
        bits.push_checked(code, 4);
    }
    bits.push(0, 2); // 8-bit DC precision
    bits.push_checked(structure, 2);
    for flag in flags {
        bits.push(u32::from(flag), 1);
    }
    bits.push(0, 1); // composite_display_flag
    bits.finish_padded()
}
