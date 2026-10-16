#![allow(unsafe_code)]

#[cfg(feature = "usb-test")]
use dvd_p4_mpeg2::ScalarMotionCompensation;
use dvd_p4_mpeg2::{MotionCompensationKernel, PredictionBlock, SpatialBlock};

#[derive(Clone, Copy)]
#[repr(C)]
struct PieMotionBlock {
    destination: *mut u8,
    forward: *const u8,
    backward: *const u8,
    destination_stride: u32,
    forward_stride: u32,
    backward_stride: u32,
    width: u32,
    height: u32,
    forward_phase: u32,
    backward_phase: u32,
    average: u32,
}

unsafe extern "C" {
    fn dvd_p4_pie_motion_block(block: *const PieMotionBlock);
    fn dvd_p4_pie_motion_blocks(blocks: *const PieMotionBlock, count: u32);
    fn dvd_p4_pie_add_residual_block(
        destination: *mut u8,
        destination_stride: u32,
        residual: *const i16,
    );
}

/// Exact ESP32-P4 PIE implementation of frame- and field-picture half-sample prediction.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PieMotionCompensation;

impl MotionCompensationKernel for PieMotionCompensation {
    fn predict(&mut self, destination: &mut [u8], reference: &[u8], block: PredictionBlock) {
        debug_assert!(matches!(block.width, 8 | 16));
        debug_assert!(block.height > 0);
        let arguments = PieMotionBlock {
            // SAFETY: the portable reconstruction layer validated every row
            // and source tap before constructing this public kernel call.
            destination: unsafe { destination.as_mut_ptr().add(block.destination_origin) },
            // SAFETY: as above; the source origin and possible right/bottom
            // taps all lie within the reference allocation.
            forward: unsafe { reference.as_ptr().add(block.source_origin) },
            backward: core::ptr::null(),
            destination_stride: block.stride as u32,
            forward_stride: block.stride as u32,
            backward_stride: 0,
            width: block.width as u32,
            height: block.height as u32,
            forward_phase: phase(block),
            backward_phase: 0,
            average: 0,
        };
        // SAFETY: `arguments` remains live for the call. Its regions were
        // checked by the portable layer, and the assembly writes only the
        // described eight- or sixteen-byte destination rows.
        unsafe { dvd_p4_pie_motion_block(&arguments) };
    }

    fn predict_strided(
        &mut self,
        destination: &mut [u8],
        stride: usize,
        reference: &[u8],
        block: PredictionBlock,
        average: bool,
    ) {
        debug_assert!(matches!(block.width, 8 | 16));
        debug_assert!(block.height > 0);
        // SAFETY: the portable layer validates the source footprint and the
        // packed destination rows. Each assembly row reads both predictions
        // before writing the result, so the integer backward input may be the
        // destination itself. It never reads the next destination row as a tap.
        unsafe {
            let target = destination.as_mut_ptr().add(block.destination_origin);
            let arguments = PieMotionBlock {
                destination: target,
                forward: reference.as_ptr().add(block.source_origin),
                backward: target.cast_const(),
                destination_stride: stride as u32,
                forward_stride: block.stride as u32,
                backward_stride: stride as u32,
                width: block.width as u32,
                height: block.height as u32,
                forward_phase: phase(block),
                backward_phase: 0,
                average: u32::from(average),
            };
            dvd_p4_pie_motion_block(&arguments);
        }
    }

    fn average(
        &mut self,
        destination: &mut [u8],
        forward_reference: &[u8],
        forward: PredictionBlock,
        backward_reference: &[u8],
        backward: PredictionBlock,
    ) {
        debug_assert_eq!(forward.destination_origin, backward.destination_origin);
        debug_assert_eq!(forward.width, backward.width);
        debug_assert_eq!(forward.height, backward.height);
        debug_assert!(matches!(forward.width, 8 | 16));
        let arguments = PieMotionBlock {
            // SAFETY: all three plans were bounds-checked by the portable
            // reconstruction layer before this call.
            destination: unsafe { destination.as_mut_ptr().add(forward.destination_origin) },
            // SAFETY: the full interpolation footprints are in range.
            forward: unsafe { forward_reference.as_ptr().add(forward.source_origin) },
            // SAFETY: the full interpolation footprints are in range.
            backward: unsafe { backward_reference.as_ptr().add(backward.source_origin) },
            destination_stride: forward.stride as u32,
            forward_stride: forward.stride as u32,
            backward_stride: backward.stride as u32,
            width: forward.width as u32,
            height: forward.height as u32,
            forward_phase: phase(forward),
            backward_phase: phase(backward),
            average: 1,
        };
        // SAFETY: `arguments` and all referenced slices remain live. The
        // assembly reads only validated taps and writes only destination rows.
        unsafe { dvd_p4_pie_motion_block(&arguments) };
    }

    fn predict_macroblock(
        &mut self,
        destination: &mut [u8],
        reference: &[u8],
        blocks: [PredictionBlock; 3],
    ) {
        let arguments = blocks.map(|block| PieMotionBlock {
            // SAFETY: all plans were bounds-checked by the portable layer.
            destination: unsafe { destination.as_mut_ptr().add(block.destination_origin) },
            // SAFETY: the interpolation footprint is in the reference slice.
            forward: unsafe { reference.as_ptr().add(block.source_origin) },
            backward: core::ptr::null(),
            destination_stride: block.stride as u32,
            forward_stride: block.stride as u32,
            backward_stride: 0,
            width: block.width as u32,
            height: block.height as u32,
            forward_phase: phase(block),
            backward_phase: 0,
            average: 0,
        });
        // SAFETY: the three argument records and checked frame regions remain
        // live for the complete batch call.
        unsafe { dvd_p4_pie_motion_blocks(arguments.as_ptr(), arguments.len() as u32) };
    }

    fn average_macroblock(
        &mut self,
        destination: &mut [u8],
        forward_reference: &[u8],
        forward: [PredictionBlock; 3],
        backward_reference: &[u8],
        backward: [PredictionBlock; 3],
    ) {
        let arguments: [PieMotionBlock; 3] = core::array::from_fn(|index| {
            let forward = forward[index];
            let backward = backward[index];
            PieMotionBlock {
                // SAFETY: all plans were bounds-checked by the portable layer.
                destination: unsafe { destination.as_mut_ptr().add(forward.destination_origin) },
                // SAFETY: both interpolation footprints are in range.
                forward: unsafe { forward_reference.as_ptr().add(forward.source_origin) },
                // SAFETY: as above for the backward reference.
                backward: unsafe { backward_reference.as_ptr().add(backward.source_origin) },
                destination_stride: forward.stride as u32,
                forward_stride: forward.stride as u32,
                backward_stride: backward.stride as u32,
                width: forward.width as u32,
                height: forward.height as u32,
                forward_phase: phase(forward),
                backward_phase: phase(backward),
                average: 1,
            }
        });
        // SAFETY: the three argument records and checked frame regions remain
        // live for the complete batch call.
        unsafe { dvd_p4_pie_motion_blocks(arguments.as_ptr(), arguments.len() as u32) };
    }

    fn add_residual_block(
        &mut self,
        destination: &mut [u8],
        origin: usize,
        stride: usize,
        residual: &SpatialBlock,
    ) {
        // SAFETY: the portable reconstruction layer checked all eight
        // destination rows. SpatialBlock always owns 64 contiguous i16 values.
        unsafe {
            dvd_p4_pie_add_residual_block(
                destination.as_mut_ptr().add(origin),
                stride as u32,
                residual.samples.as_ptr(),
            );
        }
    }
}

const fn phase(block: PredictionBlock) -> u32 {
    block.half_horizontal as u32 | ((block.half_vertical as u32) << 1)
}

/// Exercises every forward phase and every bidirectional phase pairing against
/// the portable scalar oracle, for both MPEG-2 4:2:0 block widths.
#[cfg(feature = "usb-test")]
pub fn validate_against_scalar() -> Result<u32, String> {
    const STRIDE: usize = 40;
    const ALLOCATION_LEN: usize = STRIDE * 24;
    const FORWARD_ORIGIN: usize = STRIDE + 3;
    const BACKWARD_ORIGIN: usize = STRIDE * 3 + 7;

    let mut cases = 0_u32;
    for seed in 0_u8..3 {
        let mut forward_reference = vec![0_u8; ALLOCATION_LEN];
        let mut backward_reference = vec![0_u8; ALLOCATION_LEN];
        fill_reference(&mut forward_reference, seed, false);
        fill_reference(&mut backward_reference, seed, true);

        for (width, height, stride) in [(8, 16, 40), (16, 16, 40), (8, 4, 80), (16, 8, 80)] {
            for forward_phase in 0_u8..4 {
                let forward =
                    validation_block(width, height, stride, FORWARD_ORIGIN, forward_phase);
                let mut scalar_destination = vec![0xa5; ALLOCATION_LEN];
                let mut pie_destination = scalar_destination.clone();
                ScalarMotionCompensation.predict(
                    &mut scalar_destination,
                    &forward_reference,
                    forward,
                );
                PieMotionCompensation.predict(&mut pie_destination, &forward_reference, forward);
                compare_case(
                    &scalar_destination,
                    &pie_destination,
                    "predict",
                    width,
                    forward_phase,
                    0,
                    seed,
                )?;
                cases += 1;

                for backward_phase in 0_u8..4 {
                    let backward =
                        validation_block(width, height, stride, BACKWARD_ORIGIN, backward_phase);
                    scalar_destination.fill(0x5a);
                    pie_destination.fill(0x5a);
                    ScalarMotionCompensation.average(
                        &mut scalar_destination,
                        &forward_reference,
                        forward,
                        &backward_reference,
                        backward,
                    );
                    PieMotionCompensation.average(
                        &mut pie_destination,
                        &forward_reference,
                        forward,
                        &backward_reference,
                        backward,
                    );
                    compare_case(
                        &scalar_destination,
                        &pie_destination,
                        "average",
                        width,
                        forward_phase,
                        backward_phase,
                        seed,
                    )?;
                    cases += 1;
                }
            }
        }

        // Field pictures read alternating frame rows into the existing packed
        // macroblock scratch. Check both halves, every phase, and in-place blend.
        for (width, height, origin) in [(16, 16, 0), (16, 8, 128), (8, 8, 256), (8, 4, 352)] {
            for phase in 0..4 {
                for average in [false, true] {
                    let block = PredictionBlock {
                        destination_origin: origin,
                        ..validation_block(width, height, 40, FORWARD_ORIGIN, phase)
                    };
                    let mut scalar = [0x5a; 384];
                    fill_reference(&mut scalar, seed, true);
                    let mut pie = scalar;
                    ScalarMotionCompensation.predict_strided(
                        &mut scalar,
                        width,
                        &forward_reference,
                        block,
                        average,
                    );
                    PieMotionCompensation.predict_strided(
                        &mut pie,
                        width,
                        &forward_reference,
                        block,
                        average,
                    );
                    compare_case(&scalar, &pie, "packed", width, phase, 0, seed)?;
                    cases += 1;
                }
            }
        }

        let residual = SpatialBlock {
            samples: core::array::from_fn(|index| match seed {
                0 => (index as i16 * 17).rem_euclid(512) - 256,
                1 => {
                    if index & 1 == 0 {
                        -256
                    } else {
                        255
                    }
                }
                _ => (index as i16 * 29).rem_euclid(257) - 128,
            }),
        };
        let mut scalar_destination = forward_reference.clone();
        let mut pie_destination = scalar_destination.clone();
        for stride in [STRIDE, STRIDE * 2] {
            scalar_destination.copy_from_slice(&forward_reference);
            pie_destination.copy_from_slice(&forward_reference);
            ScalarMotionCompensation.add_residual_block(
                &mut scalar_destination,
                FORWARD_ORIGIN,
                stride,
                &residual,
            );
            PieMotionCompensation.add_residual_block(
                &mut pie_destination,
                FORWARD_ORIGIN,
                stride,
                &residual,
            );
            compare_case(
                &scalar_destination,
                &pie_destination,
                "residual",
                8,
                0,
                0,
                seed,
            )?;
            cases += 1;
        }
    }
    Ok(cases)
}

#[cfg(feature = "usb-test")]
const fn validation_block(
    width: usize,
    height: usize,
    stride: usize,
    source_origin: usize,
    phase: u8,
) -> PredictionBlock {
    PredictionBlock {
        destination_origin: 85,
        source_origin,
        stride,
        width,
        height,
        half_horizontal: phase & 1 != 0,
        half_vertical: phase & 2 != 0,
    }
}

#[cfg(feature = "usb-test")]
fn fill_reference(bytes: &mut [u8], seed: u8, backward: bool) {
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = match seed {
            0 => index.to_le_bytes()[0]
                .wrapping_mul(if backward { 53 } else { 37 })
                .wrapping_add(if backward { 197 } else { 11 }),
            1 => {
                if (index + usize::from(u8::from(backward))) & 1 == 0 {
                    0
                } else {
                    u8::MAX
                }
            }
            _ => (index ^ index.rotate_right(if backward { 5 } else { 7 })).to_le_bytes()[0]
                .wrapping_add(if backward { 0x80 } else { 0x3d }),
        };
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "usb-test")]
fn compare_case(
    scalar: &[u8],
    pie: &[u8],
    kind: &str,
    width: usize,
    forward_phase: u8,
    backward_phase: u8,
    seed: u8,
) -> Result<(), String> {
    if scalar == pie {
        return Ok(());
    }
    let index = scalar
        .iter()
        .zip(pie)
        .position(|(expected, actual)| expected != actual)
        .unwrap_or(0);
    Err(format!(
        "PIE motion mismatch kind={kind} width={width} forward_phase={forward_phase} backward_phase={backward_phase} seed={seed} index={index} scalar={} pie={}",
        scalar[index], pie[index]
    ))
}
