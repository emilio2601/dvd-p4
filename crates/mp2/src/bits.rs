use crate::DecodeError;

pub(crate) struct Bits<'a> {
    bytes: &'a [u8],
    pub position: usize,
    pub crc: u16,
}

impl<'a> Bits<'a> {
    pub fn new(bytes: &'a [u8], position: usize) -> Self {
        Self {
            bytes,
            position,
            crc: 0xffff,
        }
    }

    pub fn read(&mut self, width: usize) -> Result<u32, DecodeError> {
        if self.position + width > self.bytes.len() * 8 {
            return Err(DecodeError::InvalidSyntax {
                bit: self.position,
                field: "audio data exceeds frame",
            });
        }
        let mut value = 0;
        for _ in 0..width {
            value = (value << 1)
                | u32::from((self.bytes[self.position / 8] >> (7 - self.position % 8)) & 1);
            self.position += 1;
        }
        Ok(value)
    }

    pub fn protected(&mut self, width: usize) -> Result<u32, DecodeError> {
        let value = self.read(width)?;
        // ISO/IEC 11172-3:1993, 2.4.3.1, Figure A.9: MSB first,
        // x^16 + x^15 + x^2 + 1, initial register all ones.
        for shift in (0..width).rev() {
            let feedback = (self.crc >> 15) ^ u16::from((value >> shift) & 1 != 0);
            self.crc <<= 1;
            if feedback != 0 {
                self.crc ^= 0x8005;
            }
        }
        Ok(value)
    }
}
