#![allow(unsafe_code)]

use core::mem::MaybeUninit;
#[cfg(feature = "serial-stream")]
use dvd_p4_mpeg2::ScalarQ15InverseDct;
use dvd_p4_mpeg2::{
    IDCT_BASIS_Q15, InverseDctKernel, InverseQuantizedIntraBlock, InverseQuantizedNonIntraBlock,
    SpatialBlock, inverse_dct, inverse_dct_dc_only, inverse_dct_non_intra,
};

const WIDTH: usize = 8;

#[repr(C, align(16))]
struct AlignedI16x8([i16; 8]);

#[repr(C, align(16))]
struct AlignedI16x64([i16; 64]);

#[derive(Clone, Copy)]
#[repr(C)]
struct PieIntraBlock {
    destination: *mut u8,
    stride: u32,
    samples: *const i16,
}

unsafe extern "C" {
    fn dvd_p4_pie_q15_transform(
        coefficients: *const i16,
        basis_by_frequency: *const i16,
        basis_by_output: *const i16,
        horizontal: *mut i16,
        output: *mut i16,
    );

    fn dvd_p4_pie_q15_dc_mismatch_transform(
        horizontal_dc: *const i16,
        horizontal_mismatch: *const i16,
        vertical_dc: *const i16,
        vertical_mismatch_by_output: *const i16,
        output: *mut i16,
    );

    fn dvd_p4_pie_write_intra_block(destination: *mut u8, stride: u32, samples: *const i16);
    fn dvd_p4_pie_write_intra_blocks(blocks: *const PieIntraBlock, count: u32);
}

#[unsafe(link_section = ".dram1")]
static Q15_BASIS_BY_FREQUENCY: AlignedI16x64 = q15_basis_table(true);
#[unsafe(link_section = ".dram1")]
static Q15_BASIS_BY_OUTPUT: AlignedI16x64 = q15_basis_table(false);
#[unsafe(link_section = ".dram1")]
static Q15_VERTICAL_DC: AlignedI16x8 = AlignedI16x8([IDCT_BASIS_Q15[0][0]; WIDTH]);
#[unsafe(link_section = ".dram1")]
static Q15_HORIZONTAL_MISMATCH: AlignedI16x8 = q15_horizontal_mismatch();
#[unsafe(link_section = ".dram1")]
static Q15_VERTICAL_MISMATCH_BY_OUTPUT: AlignedI16x64 = q15_vertical_mismatch_table();

/// ESP32-P4 PIE implementation of the two-round Q15 inverse DCT.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PieQ15InverseDct;

impl InverseDctKernel for PieQ15InverseDct {
    fn transform_intra(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        if block.coefficients[1..]
            .iter()
            .all(|&coefficient| coefficient == 0)
        {
            return inverse_dct(block);
        }

        transform_q15_coefficients(&block.coefficients)
    }

    #[unsafe(link_section = ".iram1")]
    fn transform_intra_dc_only(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        debug_assert!(block.coefficients[1..63].iter().all(|&value| value == 0));
        debug_assert!(matches!(block.coefficients[63], 0 | 1));
        if block.coefficients[63] == 0 {
            return inverse_dct_dc_only(block);
        }

        let horizontal_dc = AlignedI16x8([q15_horizontal_dc(block.coefficients[0]); WIDTH]);
        let mut samples = MaybeUninit::<AlignedI16x64>::uninit();
        // SAFETY: every pointer addresses a 16-byte-aligned fixed-size vector
        // or 8-by-8 matrix. The assembly reads four inputs, writes all 64 i16
        // samples without reading the output first, and restores PIE state.
        let samples = unsafe {
            dvd_p4_pie_q15_dc_mismatch_transform(
                horizontal_dc.0.as_ptr(),
                Q15_HORIZONTAL_MISMATCH.0.as_ptr(),
                Q15_VERTICAL_DC.0.as_ptr(),
                Q15_VERTICAL_MISMATCH_BY_OUTPUT.0.as_ptr(),
                samples.as_mut_ptr().cast::<i16>(),
            );
            samples.assume_init()
        };
        SpatialBlock { samples: samples.0 }
    }

    fn transform_non_intra(&mut self, block: &InverseQuantizedNonIntraBlock) -> SpatialBlock {
        if block.coefficients[1..]
            .iter()
            .all(|&coefficient| coefficient == 0)
        {
            return inverse_dct_non_intra(block);
        }
        transform_q15_coefficients(&block.coefficients)
    }

    fn transform_non_intra_coefficients(&mut self, coefficients: &[i16; 64]) -> SpatialBlock {
        if coefficients[1..]
            .iter()
            .all(|&coefficient| coefficient == 0)
        {
            return inverse_dct_non_intra(&InverseQuantizedNonIntraBlock {
                coefficients: *coefficients,
            });
        }
        transform_q15_coefficients(coefficients)
    }

    #[unsafe(link_section = ".iram1")]
    fn transform_non_intra_dc_only(
        &mut self,
        block: &InverseQuantizedNonIntraBlock,
    ) -> SpatialBlock {
        debug_assert!(block.coefficients[1..63].iter().all(|&value| value == 0));
        debug_assert!(matches!(block.coefficients[63], 0 | 1));
        if block.coefficients[63] == 0 {
            let horizontal = q15_horizontal_dc(block.coefficients[0]);
            let sample = saturate(round_shift_const(
                i64::from(horizontal) * i64::from(IDCT_BASIS_Q15[0][0]),
                18,
            ));
            return SpatialBlock {
                samples: [sample; 64],
            };
        }

        let horizontal_dc = AlignedI16x8([q15_horizontal_dc(block.coefficients[0]); WIDTH]);
        let mut samples = MaybeUninit::<AlignedI16x64>::uninit();
        // SAFETY: this is the same exact DC-plus-mismatch transform used by
        // intra blocks; the inverse-DCT calculation depends only on the
        // inverse-quantized coefficients, not the macroblock coding mode. It
        // writes every output lane before Rust assumes the matrix initialized.
        let samples = unsafe {
            dvd_p4_pie_q15_dc_mismatch_transform(
                horizontal_dc.0.as_ptr(),
                Q15_HORIZONTAL_MISMATCH.0.as_ptr(),
                Q15_VERTICAL_DC.0.as_ptr(),
                Q15_VERTICAL_MISMATCH_BY_OUTPUT.0.as_ptr(),
                samples.as_mut_ptr().cast::<i16>(),
            );
            samples.assume_init()
        };
        SpatialBlock { samples: samples.0 }
    }

    fn transform_non_intra_dc_only_coefficients(
        &mut self,
        coefficients: &[i16; 64],
    ) -> SpatialBlock {
        self.transform_non_intra_dc_only(&InverseQuantizedNonIntraBlock {
            coefficients: *coefficients,
        })
    }

    fn write_intra_block(
        &mut self,
        destination: &mut [u8],
        origin: usize,
        stride: usize,
        block: &SpatialBlock,
    ) {
        write_intra_block(destination, origin, stride, block);
    }

    fn write_intra_macroblock(
        &mut self,
        destination: &mut [u8],
        placements: &[(usize, usize, &SpatialBlock); 6],
    ) {
        write_intra_macroblock(destination, placements);
    }
}

fn write_intra_block(destination: &mut [u8], origin: usize, stride: usize, block: &SpatialBlock) {
    // SAFETY: the portable reconstruction layer validated all eight rows;
    // SpatialBlock contains 64 contiguous signed 16-bit samples.
    unsafe {
        dvd_p4_pie_write_intra_block(
            destination.as_mut_ptr().add(origin),
            stride as u32,
            block.samples.as_ptr(),
        );
    }
}

fn write_intra_macroblock(destination: &mut [u8], placements: &[(usize, usize, &SpatialBlock); 6]) {
    let blocks = placements.map(|(origin, stride, block)| PieIntraBlock {
        // SAFETY: every placement was validated by the portable layer.
        destination: unsafe { destination.as_mut_ptr().add(origin) },
        stride: stride as u32,
        samples: block.samples.as_ptr(),
    });
    // SAFETY: the six records and all referenced regions remain live for the
    // call; each record describes one checked eight-by-eight destination.
    unsafe { dvd_p4_pie_write_intra_blocks(blocks.as_ptr(), blocks.len() as u32) };
}

fn transform_q15_coefficients(coefficients: &[i16; 64]) -> SpatialBlock {
    let mut horizontal = MaybeUninit::<AlignedI16x64>::uninit();
    let mut samples = MaybeUninit::<AlignedI16x64>::uninit();
    // SAFETY: the three input pointers address complete 16-byte-aligned 8-by-8
    // i16 matrices. The assembly writes all 64 horizontal intermediates and
    // all 64 output samples before returning, without reading either output
    // allocation first, and restores CFG/SAR. Only the fully written samples
    // are assumed initialized below.
    let samples = unsafe {
        dvd_p4_pie_q15_transform(
            coefficients.as_ptr(),
            Q15_BASIS_BY_FREQUENCY.0.as_ptr(),
            Q15_BASIS_BY_OUTPUT.0.as_ptr(),
            horizontal.as_mut_ptr().cast::<i16>(),
            samples.as_mut_ptr().cast::<i16>(),
        );
        samples.assume_init()
    };
    SpatialBlock { samples: samples.0 }
}

/// Validates the non-intra PIE entry point against the portable Q15 contract.
#[cfg(feature = "serial-stream")]
pub fn validate_non_intra_against_scalar() -> Result<u32, String> {
    let mut scalar = ScalarQ15InverseDct;
    let mut pie = PieQ15InverseDct;
    let mut cases = 0_u32;

    for dc in -2048_i16..=2047 {
        let mut coefficients = [0_i16; 64];
        coefficients[0] = dc;
        coefficients[63] = i16::from(dc & 1 == 0);
        validate_non_intra_case(&mut scalar, &mut pie, coefficients, cases)?;
        cases += 1;

        let block = InverseQuantizedNonIntraBlock { coefficients };
        let expected = scalar.transform_non_intra(&block);
        let actual = pie.transform_non_intra_dc_only(&block);
        if actual != expected {
            return Err(format!(
                "PIE non-intra DC-only mismatch case={cases} dc={dc}"
            ));
        }
        cases += 1;
    }

    let mut state = 0x42ed_94b7_1a6c_3085_u64;
    for case in 0_usize..512 {
        let density = 1_usize << (case % 6);
        let mut coefficients = [0_i16; 64];
        for ordinal in 0..density {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let position = (case * 29 + ordinal * 37) % coefficients.len();
            let value = i32::try_from((state >> 32) & 0xfff).expect("twelve bits fit i32") - 2048;
            coefficients[position] = i16::try_from(value).expect("generated coefficient fits i16");
        }
        let sum = coefficients
            .iter()
            .map(|&value| i32::from(value))
            .sum::<i32>();
        if sum & 1 == 0 {
            coefficients[63] ^= 1;
        }
        validate_non_intra_case(&mut scalar, &mut pie, coefficients, cases)?;
        cases += 1;
    }

    for seed in 0_i16..3 {
        let block = SpatialBlock {
            samples: core::array::from_fn(|index| match seed {
                0 => index as i16 * 13 - 320,
                1 => {
                    if index & 1 == 0 {
                        i16::MIN
                    } else {
                        i16::MAX
                    }
                }
                _ => index as i16 * 7 - 96,
            }),
        };
        let mut expected = vec![0xa5_u8; 512];
        let mut actual = expected.clone();
        ScalarQ15InverseDct.write_intra_block(&mut expected, 5, 32, &block);
        pie.write_intra_block(&mut actual, 5, 32, &block);
        if actual != expected {
            let index = actual
                .iter()
                .zip(expected.iter())
                .position(|(actual, expected)| actual != expected)
                .unwrap_or(0);
            return Err(format!(
                "PIE intra placement mismatch seed={seed} index={index} scalar={} pie={}",
                expected[index], actual[index]
            ));
        }
        cases += 1;
    }
    Ok(cases)
}

#[cfg(feature = "serial-stream")]
fn validate_non_intra_case(
    scalar: &mut ScalarQ15InverseDct,
    pie: &mut PieQ15InverseDct,
    coefficients: [i16; 64],
    case: u32,
) -> Result<(), String> {
    let block = InverseQuantizedNonIntraBlock { coefficients };
    let expected = scalar.transform_non_intra(&block);
    let actual = pie.transform_non_intra(&block);
    if actual != expected {
        return report_non_intra_mismatch("dense", case, &expected, &actual);
    }
    Ok(())
}

#[cfg(feature = "serial-stream")]
fn report_non_intra_mismatch(
    path: &str,
    case: u32,
    expected: &SpatialBlock,
    actual: &SpatialBlock,
) -> Result<(), String> {
    let index = expected
        .samples
        .iter()
        .zip(actual.samples.iter())
        .position(|(expected, actual)| *expected != *actual)
        .unwrap_or(0);
    Err(format!(
        "PIE non-intra Q15 {path} mismatch case={case} sample={index} scalar={} pie={}",
        expected.samples[index], actual.samples[index]
    ))
}

const fn q15_basis_table(transpose: bool) -> AlignedI16x64 {
    let mut output = [0_i16; 64];
    let mut outer = 0;
    while outer < WIDTH {
        let mut inner = 0;
        while inner < WIDTH {
            output[outer * WIDTH + inner] = if transpose {
                IDCT_BASIS_Q15[inner][outer]
            } else {
                IDCT_BASIS_Q15[outer][inner]
            };
            inner += 1;
        }
        outer += 1;
    }
    AlignedI16x64(output)
}

const fn q15_horizontal_mismatch() -> AlignedI16x8 {
    let mut output = [0_i16; WIDTH];
    let mut x = 0;
    while x < WIDTH {
        output[x] = round_shift_const(IDCT_BASIS_Q15[x][7] as i64, 14) as i16;
        x += 1;
    }
    AlignedI16x8(output)
}

const fn q15_vertical_mismatch_table() -> AlignedI16x64 {
    let mut output = [0_i16; 64];
    let mut y = 0;
    while y < WIDTH {
        let mut x = 0;
        while x < WIDTH {
            output[y * WIDTH + x] = IDCT_BASIS_Q15[y][7];
            x += 1;
        }
        y += 1;
    }
    AlignedI16x64(output)
}

fn q15_horizontal_dc(dc: i16) -> i16 {
    i16::try_from(round_shift_const(
        i64::from(dc) * i64::from(IDCT_BASIS_Q15[0][0]),
        14,
    ))
    .expect("Q15 DC horizontal intermediate fits i16")
}

const fn round_shift_const(value: i64, shift: u32) -> i64 {
    let scale = 1_i64 << shift;
    let half = scale / 2;
    if value < 0 {
        (value - half) / scale
    } else {
        (value + half) / scale
    }
}

fn saturate(value: i64) -> i16 {
    i16::try_from(value.clamp(-256, 255)).expect("clamped IDCT sample fits i16")
}
