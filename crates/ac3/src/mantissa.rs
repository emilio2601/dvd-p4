//! Mantissa reconstruction, ETSI TS 102 366 V1.4.1, 6.3.
use crate::{Coefficient, DecodeError, bits::Bits};

#[cfg(not(feature = "f32-synthesis"))]
#[allow(clippy::cast_precision_loss)] // All call sites use N <= 15.
const fn quantizer<const N: usize>() -> [Coefficient; N] {
    let mut values = [0.0; N];
    let mut code = 0;
    while code < N {
        values[code] = (2.0 * code as f64 - (N - 1) as f64) / N as f64;
        code += 1;
    }
    values
}
#[cfg(feature = "f32-synthesis")]
#[allow(clippy::cast_precision_loss)] // All call sites use N <= 15.
const fn quantizer<const N: usize>() -> [Coefficient; N] {
    let mut values = [0.0; N];
    let mut code = 0;
    while code < N {
        values[code] = (2.0 * code as f32 - (N - 1) as f32) / N as f32;
        code += 1;
    }
    values
}

const QUANT3: [Coefficient; 3] = quantizer();
const QUANT5: [Coefficient; 5] = quantizer();
const QUANT7: [Coefficient; 7] = quantizer();
const QUANT11: [Coefficient; 11] = quantizer();
const QUANT15: [Coefficient; 15] = quantizer();

#[derive(Default)]
pub(crate) struct Groups {
    values: [[u16; 3]; 3],
    left: [usize; 3],
}

pub(crate) fn scale(exponent: u8) -> Coefficient {
    // Exact for the bounded exponents of coefficients and coordinates.
    #[cfg(feature = "f32-synthesis")]
    {
        f32::from_bits(u32::from(127 - u16::from(exponent)) << 23)
    }
    #[cfg(not(feature = "f32-synthesis"))]
    {
        f64::from_bits(u64::from(1023 - u16::from(exponent)) << 52)
    }
}

pub(crate) fn noise(state: &mut u32) -> Coefficient {
    // Independent deterministic generator. The standard permits any reasonably
    // random uniform sequence (6.3.4); oracle sample equality is not required.
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    #[cfg(feature = "f32-synthesis")]
    {
        #[allow(clippy::cast_precision_loss)]
        let value = *state as f32;
        (value * (1.0 / 2_147_483_648.0) - 1.0) * core::f32::consts::FRAC_1_SQRT_2
    }
    #[cfg(not(feature = "f32-synthesis"))]
    {
        (f64::from(*state) / 4_294_967_296.0 * 2.0 - 1.0) * core::f64::consts::FRAC_1_SQRT_2
    }
}

impl Groups {
    pub(crate) fn read(
        &mut self,
        bits: &mut Bits<'_>,
        bap: u8,
    ) -> Result<Coefficient, DecodeError> {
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
                // A power-of-two scale is exact in binary floating point.
                #[cfg(feature = "f32-synthesis")]
                {
                    #[allow(clippy::cast_precision_loss)]
                    let value = signed as f32;
                    let scale = f32::from_bits((128 - u32::try_from(width).unwrap()) << 23);
                    return Ok(value * scale);
                }
                #[cfg(not(feature = "f32-synthesis"))]
                {
                    let scale = f64::from_bits((1024 - width as u64) << 52);
                    return Ok(f64::from(signed) * scale);
                }
            }
        };
        if code >= levels {
            return Err(DecodeError::InvalidSyntax {
                bit: bits.position,
                field: "mantissa code",
            });
        }
        let values = match levels {
            3 => &QUANT3[..],
            5 => &QUANT5[..],
            7 => &QUANT7[..],
            11 => &QUANT11[..],
            _ => &QUANT15[..],
        };
        Ok(values[code as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::{Groups, QUANT3, QUANT5, QUANT7, QUANT11, QUANT15};
    use crate::bits::Bits;

    #[test]
    fn quantizer_tables_and_binary_scales_match_the_division_reference() {
        for (levels, values) in [
            (3, &QUANT3[..]),
            (5, &QUANT5[..]),
            (7, &QUANT7[..]),
            (11, &QUANT11[..]),
            (15, &QUANT15[..]),
        ] {
            for (code, &value) in values.iter().enumerate() {
                #[cfg(feature = "f32-synthesis")]
                let reference = {
                    let code = f32::from(u16::try_from(code).unwrap());
                    let levels = f32::from(u16::try_from(levels).unwrap());
                    (2.0 * code - (levels - 1.0)) / levels
                };
                #[cfg(not(feature = "f32-synthesis"))]
                let reference = (2.0 * f64::from(u32::try_from(code).unwrap())
                    - f64::from(levels - 1))
                    / f64::from(levels);
                assert_eq!(value.to_bits(), reference.to_bits());
            }
        }
        for width in 5..=16 {
            let scale = f64::from_bits((1024 - u64::try_from(width).unwrap()) << 52);
            for signed in [
                -(1_i32 << (width - 1)),
                -1,
                0,
                1,
                (1_i32 << (width - 1)) - 1,
            ] {
                assert_eq!(
                    (f64::from(signed) * scale).to_bits(),
                    (f64::from(signed) / f64::from(1_u32 << (width - 1))).to_bits()
                );
            }
        }
    }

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
            let tolerance = if cfg!(feature = "f32-synthesis") {
                1e-7
            } else {
                1e-12
            };
            assert!((value - expected).abs() < tolerance);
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
