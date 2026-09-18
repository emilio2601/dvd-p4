//! Mantissa reconstruction, ETSI TS 102 366 V1.4.1, 6.3.
use crate::{DecodeError, bits::Bits};

#[derive(Default)]
pub(crate) struct Groups {
    values: [[u16; 3]; 3],
    left: [usize; 3],
}

pub(crate) fn scale(exponent: u8) -> f64 {
    // Exact for the bounded exponents of coefficients and coordinates.
    f64::from_bits(u64::from(1023 - u16::from(exponent)) << 52)
}

pub(crate) fn noise(state: &mut u32) -> f64 {
    // Independent deterministic generator. The standard permits any reasonably
    // random uniform sequence (6.3.4); oracle sample equality is not required.
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    (f64::from(*state) / 4_294_967_296.0 * 2.0 - 1.0) * core::f64::consts::FRAC_1_SQRT_2
}

impl Groups {
    pub(crate) fn read(&mut self, bits: &mut Bits<'_>, bap: u8) -> Result<f64, DecodeError> {
        let (code, levels) = match bap {
            0 => return Ok(0.0),
            1 | 2 | 4 => {
                let (slot, levels, count, width) = match bap {
                    1 => (0, 3, 3, 5),
                    2 => (1, 5, 3, 7),
                    _ => (2, 11, 2, 7),
                };
                if self.left[slot] == 0 {
                    let mut packed = bits.read(width)?;
                    let limit = if count == 3 {
                        levels * levels * levels
                    } else {
                        levels * levels
                    };
                    if packed >= limit {
                        return Err(DecodeError::InvalidSyntax {
                            bit: bits.position - width,
                            field: "grouped mantissa",
                        });
                    }
                    for index in (0..count).rev() {
                        self.values[slot][index] = packed % levels;
                        packed /= levels;
                    }
                    self.left[slot] = count;
                }
                let code = self.values[slot][count - self.left[slot]];
                self.left[slot] -= 1;
                (code, levels)
            }
            3 => (bits.read(3)?, 7),
            5 => (bits.read(4)?, 15),
            _ => {
                let width = match bap {
                    6..=13 => usize::from(bap - 1),
                    14 => 14,
                    _ => 16,
                };
                let code = i32::from(bits.read(width)?);
                let signed = if code & (1 << (width - 1)) != 0 {
                    code - (1 << width)
                } else {
                    code
                };
                return Ok(f64::from(signed) / f64::from(1_u32 << (width - 1)));
            }
        };
        if code >= levels {
            return Err(DecodeError::InvalidSyntax {
                bit: bits.position,
                field: "mantissa code",
            });
        }
        Ok((2.0 * f64::from(code) - f64::from(levels - 1)) / f64::from(levels))
    }
}

#[cfg(test)]
mod tests {
    use super::Groups;
    use crate::bits::Bits;

    #[test]
    fn grouped_values_survive_interleaving_quantizers() {
        // 10101 (base-3 digits 2,1,0), 1101100 (base-5 digits 4,1,3),
        // 1111000 (base-11 digits 10,10), then unused padding.
        let input = [0b1010_1110, 0b1100_1111, 0b0000_0000];
        let mut bits = Bits::new(&input, 0);
        let mut groups = Groups::default();
        for (bap, expected) in [
            (1, 2.0 / 3.0),
            (2, 4.0 / 5.0),
            (1, 0.0),
            (4, 10.0 / 11.0),
            (2, -2.0 / 5.0),
            (1, -2.0 / 3.0),
            (4, 10.0 / 11.0),
            (2, 2.0 / 5.0),
        ] {
            let value = groups.read(&mut bits, bap).unwrap();
            assert!((value - expected).abs() < 1e-12);
        }
        assert_eq!(bits.position, 19);
    }

    #[test]
    fn rejects_reserved_quantizer_codes() {
        for (bap, input) in [
            (1, 0b1101_1000),
            (2, 0b1111_1010),
            (3, 0b1110_0000),
            (4, 0b1111_0010),
            (5, 0b1111_0000),
        ] {
            assert!(
                Groups::default()
                    .read(&mut Bits::new(&[input], 0), bap)
                    .is_err()
            );
        }
    }

    #[test]
    fn signed_mantissas_include_full_negative_scale() {
        for bap in 6..=15 {
            let value = Groups::default()
                .read(&mut Bits::new(&[0x80, 0], 0), bap)
                .unwrap();
            assert!((value + 1.0).abs() < 1e-12);
        }
    }
}
