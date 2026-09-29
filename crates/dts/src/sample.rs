//! Core sample index unpacking from ETSI TS 102 114 V1.4.1, 5.5 and C.2.1.

use crate::{bits::Bits, huffman_tables};

/// Failure to unpack quantized subband samples.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SampleError {
    Truncated,
    InvalidQuantizer,
    InvalidBlockCode,
    InvalidCodeword,
    InvalidSampleCount,
}

fn huffman(bits: &mut Bits<'_>, allocation: u8, selector: u8) -> Result<i32, SampleError> {
    let table =
        huffman_tables::codewords(allocation, selector).ok_or(SampleError::InvalidQuantizer)?;
    let longest = table.iter().map(|word| word >> 16).max().unwrap_or(0) as usize;
    let start = bits.offset();
    let peek_width = longest.min(bits.remaining());
    let peek = bits.read(peek_width).map_err(|_| SampleError::Truncated)?;
    let mut matched = None;
    for (index, &word) in table.iter().enumerate() {
        let width = (word >> 16) as usize;
        if width <= peek_width
            && peek >> (peek_width - width) == word & 0xffff
            && matched.is_none_or(|(_, earlier_width)| width < earlier_width)
        {
            matched = Some((index, width));
        }
    }
    if let Some((index, width)) = matched {
        bits.set_offset(start + width)
            .map_err(|_| SampleError::Truncated)?;
        let magnitude =
            i32::try_from(index.div_ceil(2)).map_err(|_| SampleError::InvalidCodeword)?;
        Ok(if index.is_multiple_of(2) {
            -magnitude
        } else {
            magnitude
        })
    } else if peek_width < longest {
        Err(SampleError::Truncated)
    } else {
        Err(SampleError::InvalidCodeword)
    }
}

/// Read one subband's eight quantized sample indexes in a subsubframe.
///
/// `allocation` is the ABITS index and `selector` is the channel's SEL value
/// for that index. For ABITS 11–26, the selector is ignored.
///
/// # Errors
/// Checks quantizer, input bounds, and codewords.
pub fn read_sample_indices(
    frame: &[u8],
    bit_offset: &mut usize,
    allocation: u8,
    selector: u8,
) -> Result<[i32; 8], SampleError> {
    read_sample_indices_count(frame, bit_offset, allocation, selector, 8)
}

/// Read up to eight quantized indexes from a normal or partial subsubframe.
/// Unused entries in the returned array are zero.
///
/// # Errors
/// Checks sample count, quantizer, input bounds, and codewords.
pub(crate) fn read_sample_indices_count(
    frame: &[u8],
    bit_offset: &mut usize,
    allocation: u8,
    selector: u8,
    count: usize,
) -> Result<[i32; 8], SampleError> {
    if count > 8 {
        return Err(SampleError::InvalidSampleCount);
    }
    let mut bits = Bits::new(frame);
    bits.set_offset(*bit_offset)
        .map_err(|_| SampleError::Truncated)?;
    let samples = match allocation {
        0 => [0; 8],
        1..=7 => {
            let terminal = match allocation {
                1 => 1,
                2..=5 => 3,
                _ => 7,
            };
            if selector > terminal {
                return Err(SampleError::InvalidQuantizer);
            }
            if selector != terminal {
                let mut samples = [0; 8];
                for sample in &mut samples[..count] {
                    *sample = huffman(&mut bits, allocation, selector)?;
                }
                *bit_offset = bits.offset();
                return Ok(samples);
            }
            let (levels, width) = match allocation {
                1 => (3, 7),
                2 => (5, 10),
                3 => (7, 12),
                4 => (9, 13),
                5 => (13, 15),
                6 => (17, 17),
                _ => (25, 19),
            };
            let mut samples = [0; 8];
            for group in samples
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .take(count.div_ceil(4))
            {
                let mut code = bits.read(width).map_err(|_| SampleError::Truncated)?;
                for sample in group {
                    *sample = i32::try_from(code % levels)
                        .map_err(|_| SampleError::InvalidBlockCode)?
                        - i32::try_from((levels - 1) / 2)
                            .map_err(|_| SampleError::InvalidBlockCode)?;
                    code /= levels;
                }
                if code != 0 {
                    return Err(SampleError::InvalidBlockCode);
                }
            }
            samples
        }
        8..=26 => {
            if allocation <= 10 && selector != 7 {
                if selector > 7 {
                    return Err(SampleError::InvalidQuantizer);
                }
                let mut samples = [0; 8];
                for sample in &mut samples[..count] {
                    *sample = huffman(&mut bits, allocation, selector)?;
                }
                *bit_offset = bits.offset();
                return Ok(samples);
            }
            let width = usize::from(allocation - 3);
            let mut samples = [0; 8];
            for sample in &mut samples[..count] {
                let code = bits.read(width).map_err(|_| SampleError::Truncated)?;
                // Direct indexes are two's-complement values of this width.
                let shift = 32 - width;
                *sample = (code << shift).cast_signed() >> shift;
            }
            samples
        }
        _ => return Err(SampleError::InvalidQuantizer),
    };
    *bit_offset = bits.offset();
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::{SampleError, huffman, read_sample_indices, read_sample_indices_count};
    use crate::{bits::Bits, huffman_tables};

    #[test]
    fn all_published_huffman_codes_decode_to_their_levels() {
        for allocation in 1..=10 {
            for selector in 0..=6 {
                let Some(table) = huffman_tables::codewords(allocation, selector) else {
                    continue;
                };
                for (index, &entry) in table.iter().enumerate() {
                    let width = usize::try_from(entry >> 16).unwrap();
                    let code = entry & 0xffff;
                    let aligned = u16::try_from(code << (16 - width)).unwrap();
                    let bytes = aligned.to_be_bytes();
                    let mut bits = Bits::new(&bytes);
                    let expected = i32::try_from(index.div_ceil(2)).unwrap()
                        * if index.is_multiple_of(2) { -1 } else { 1 };
                    assert_eq!(huffman(&mut bits, allocation, selector), Ok(expected));
                    assert_eq!(bits.offset(), width);
                }
            }
        }
    }

    #[test]
    fn three_level_block_decodes_minimum_and_maximum() {
        // C.2.1: indexes 0 and 80 represent four -1 and four +1 values.
        let mut bit = 0;
        assert_eq!(
            read_sample_indices(&[0x01, 0x40], &mut bit, 1, 1).unwrap(),
            [-1, -1, -1, -1, 1, 1, 1, 1]
        );
        assert_eq!(bit, 14);
        let mut bit = 0;
        assert_eq!(
            read_sample_indices(&[0xff, 0xff], &mut bit, 1, 1),
            Err(SampleError::InvalidBlockCode)
        );
        assert_eq!(bit, 0);
    }

    #[test]
    fn direct_indexes_sign_extend_and_skip_zero_allocation() {
        let mut bit = 0;
        assert_eq!(
            read_sample_indices(&[0xff; 8], &mut bit, 8, 7).unwrap(),
            [-1; 8]
        );
        assert_eq!(bit, 40);
        assert_eq!(
            read_sample_indices(&[], &mut bit, 0, 0),
            Err(SampleError::Truncated)
        );
        let mut bit = 0;
        assert_eq!(read_sample_indices(&[], &mut bit, 0, 0).unwrap(), [0; 8]);
        assert_eq!(bit, 0);
    }

    #[test]
    fn partial_subsubframe_reads_only_its_coded_samples() {
        let mut bit = 0;
        assert_eq!(
            read_sample_indices_count(&[0xff; 4], &mut bit, 8, 7, 5).unwrap(),
            [-1, -1, -1, -1, -1, 0, 0, 0]
        );
        assert_eq!(bit, 25);
        let mut bit = 0;
        assert_eq!(
            read_sample_indices_count(&[0x01, 0x40], &mut bit, 1, 1, 5).unwrap()[..5],
            [-1, -1, -1, -1, 1]
        );
        assert_eq!(bit, 14);
    }
}
