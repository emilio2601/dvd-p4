//! Progressive 4:2:0 intra and forward-predicted reconstruction from ITU-T H.262
//! (02/2000), clauses 6.1.3 and 6.3.17, Figure 6-10, and clauses 7.6
//! and 7.6.8.

use crate::{
    FrameLayout, SpatialBlock,
    motion::{MotionDirection, MotionVector},
};

const BLOCK_WIDTH: usize = 8;
const LUMA_BLOCKS: usize = 4;
const BLOCKS_PER_MACROBLOCK: usize = 6;

/// Frame storage that cannot satisfy a validated layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameStorageError {
    /// Caller-owned storage is shorter than its layout requires.
    FrameTooShort {
        /// Bytes required by the frame layout.
        required: usize,
        /// Bytes supplied by the caller.
        actual: usize,
    },
}

/// A destination that cannot hold the requested intra macroblock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntraMacroblockReconstructionError {
    /// The caller-owned frame allocation is shorter than its layout requires.
    FrameTooShort {
        /// Bytes required by the frame layout.
        required: usize,
        /// Bytes supplied by the caller.
        actual: usize,
    },
    /// The absolute macroblock address lies outside the coded frame.
    AddressOutOfRange {
        /// Supplied absolute macroblock address.
        address: u16,
        /// Number of macroblocks in the coded frame.
        macroblock_count: usize,
    },
}

/// A destination or reference that cannot support one predicted macroblock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterMacroblockReconstructionError {
    /// Current or reference storage is shorter than the checked layout.
    FrameTooShort {
        /// Bytes required by the frame layout.
        required: usize,
        /// Bytes supplied by the caller.
        actual: usize,
    },
    /// The absolute macroblock address lies outside the coded frame.
    AddressOutOfRange {
        /// Supplied absolute macroblock address.
        address: u16,
        /// Number of macroblocks in the coded frame.
        macroblock_count: usize,
    },
    /// A motion vector requires samples outside one coded reference plane.
    PredictionOutOfBounds {
        /// Plane index: zero Y, one Cb, two Cr.
        plane: u8,
        /// Requested integer source x coordinate.
        source_x: i32,
        /// Requested integer source y coordinate.
        source_y: i32,
    },
}

/// One or both temporal sources for a progressive frame-predicted macroblock.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FramePrediction<'a> {
    Forward {
        reference: &'a [u8],
        vector: MotionVector,
    },
    Backward {
        reference: &'a [u8],
        vector: MotionVector,
    },
    Bidirectional {
        forward_reference: &'a [u8],
        forward_vector: MotionVector,
        backward_reference: &'a [u8],
        backward_vector: MotionVector,
    },
}

/// Checked B-picture reconstruction failure and the temporal source involved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FramePredictionReconstructionError {
    /// `None` identifies the destination or absolute macroblock address.
    pub direction: Option<MotionDirection>,
    pub error: InterMacroblockReconstructionError,
}

impl From<FrameStorageError> for IntraMacroblockReconstructionError {
    fn from(error: FrameStorageError) -> Self {
        match error {
            FrameStorageError::FrameTooShort { required, actual } => {
                Self::FrameTooShort { required, actual }
            }
        }
    }
}

impl From<FrameStorageError> for InterMacroblockReconstructionError {
    fn from(error: FrameStorageError) -> Self {
        match error {
            FrameStorageError::FrameTooShort { required, actual } => {
                Self::FrameTooShort { required, actual }
            }
        }
    }
}

/// Reconstructs and places one progressive 4:2:0 intra macroblock.
///
/// Blocks zero through three form the 16-by-16 luma region in raster order;
/// blocks four and five are the corresponding 8-by-8 Cb and Cr regions. H.262
/// clause 7.6 specifies a zero prediction for intra macroblocks, so each signed
/// IDCT sample is saturated directly to `[0, 255]` without a level shift.
///
/// The destination uses the coded dimensions, strides, and plane offsets from
/// `layout`, including macroblock padding outside the visible dimensions. The
/// function is deterministic, allocation-free, and validates every possible
/// error before mutating `frame`.
///
/// # Errors
///
/// Returns [`IntraMacroblockReconstructionError::FrameTooShort`] when `frame`
/// cannot hold the complete layout, or
/// [`IntraMacroblockReconstructionError::AddressOutOfRange`] when `address`
/// does not identify a coded macroblock. The destination is unchanged in both
/// cases.
pub fn reconstruct_intra_macroblock(
    layout: FrameLayout,
    frame: &mut [u8],
    address: u16,
    blocks: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
) -> Result<(), IntraMacroblockReconstructionError> {
    let macroblock_width = usize::from(layout.coded_width) / (2 * BLOCK_WIDTH);
    let macroblock_height = usize::from(layout.coded_height) / (2 * BLOCK_WIDTH);
    let macroblock_count = macroblock_width * macroblock_height;
    let address_index = usize::from(address);

    if address_index >= macroblock_count {
        return Err(IntraMacroblockReconstructionError::AddressOutOfRange {
            address,
            macroblock_count,
        });
    }
    validate_frame_len(layout, frame.len())?;

    let macroblock_row = address_index / macroblock_width;
    let macroblock_column = address_index % macroblock_width;
    let luma_origin =
        macroblock_row * 2 * BLOCK_WIDTH * layout.y_stride + macroblock_column * 2 * BLOCK_WIDTH;
    for (block_index, block) in blocks[..LUMA_BLOCKS].iter().enumerate() {
        let block_row = block_index / 2;
        let block_column = block_index % 2;
        let origin =
            luma_origin + block_row * BLOCK_WIDTH * layout.y_stride + block_column * BLOCK_WIDTH;
        write_block(frame, origin, layout.y_stride, block);
    }

    let chroma_origin =
        macroblock_row * BLOCK_WIDTH * layout.chroma_stride + macroblock_column * BLOCK_WIDTH;
    write_block(
        frame,
        layout.cb_offset + chroma_origin,
        layout.chroma_stride,
        &blocks[4],
    );
    write_block(
        frame,
        layout.cr_offset + chroma_origin,
        layout.chroma_stride,
        &blocks[5],
    );

    Ok(())
}

/// Reconstructs one progressive 4:2:0 forward-predicted macroblock with the
/// scalar half-sample kernel, then adds six spatial residual blocks.
///
/// # Errors
///
/// Validates both frames, the macroblock address, and every source tap before
/// mutating the destination.
pub(crate) fn reconstruct_inter_macroblock(
    layout: FrameLayout,
    frame: &mut [u8],
    reference: &[u8],
    address: u16,
    vector: MotionVector,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
) -> Result<(), InterMacroblockReconstructionError> {
    if frame.len() < layout.allocation_len() {
        return Err(InterMacroblockReconstructionError::FrameTooShort {
            required: layout.allocation_len(),
            actual: frame.len(),
        });
    }
    if reference.len() < layout.allocation_len() {
        return Err(InterMacroblockReconstructionError::FrameTooShort {
            required: layout.allocation_len(),
            actual: reference.len(),
        });
    }
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let macroblock_height = usize::from(layout.coded_height) / 16;
    let macroblock_count = macroblock_width * macroblock_height;
    let address_index = usize::from(address);
    if address_index >= macroblock_count {
        return Err(InterMacroblockReconstructionError::AddressOutOfRange {
            address,
            macroblock_count,
        });
    }
    let row = address_index / macroblock_width;
    let column = address_index % macroblock_width;
    let luma = checked_prediction(
        0,
        column * 16,
        row * 16,
        16,
        16,
        usize::from(layout.coded_width),
        usize::from(layout.coded_height),
        layout.y_stride,
        0,
        vector,
    )?;
    let chroma_vector = MotionVector {
        horizontal: vector.horizontal / 2,
        vertical: vector.vertical / 2,
    };
    let chroma_width = usize::from(layout.coded_width) / 2;
    let chroma_height = usize::from(layout.coded_height) / 2;
    let cb = checked_prediction(
        1,
        column * 8,
        row * 8,
        8,
        8,
        chroma_width,
        chroma_height,
        layout.chroma_stride,
        layout.cb_offset,
        chroma_vector,
    )?;
    let cr = checked_prediction(
        2,
        column * 8,
        row * 8,
        8,
        8,
        chroma_width,
        chroma_height,
        layout.chroma_stride,
        layout.cr_offset,
        chroma_vector,
    )?;

    predict_halfpel_block_scalar(frame, reference, luma);
    predict_halfpel_block_scalar(frame, reference, cb);
    predict_halfpel_block_scalar(frame, reference, cr);
    add_residual_blocks(layout, frame, address_index, residuals);
    Ok(())
}

/// Reconstructs one progressive B-picture macroblock from one or two frame
/// predictions, then adds six spatial residual blocks.
///
/// H.262 (02/2000), clauses 7.6.4, 7.6.7.1, and 7.6.8 require each temporal
/// prediction to be interpolated independently, bidirectional samples to be
/// rounded to nearest, and residuals to be added only to the combined result.
/// Every source tap for every active direction is checked before the first
/// destination sample is written.
pub(crate) fn reconstruct_frame_predicted_macroblock(
    layout: FrameLayout,
    frame: &mut [u8],
    prediction: FramePrediction<'_>,
    address: u16,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
) -> Result<(), FramePredictionReconstructionError> {
    if frame.len() < layout.allocation_len() {
        return Err(FramePredictionReconstructionError {
            direction: None,
            error: InterMacroblockReconstructionError::FrameTooShort {
                required: layout.allocation_len(),
                actual: frame.len(),
            },
        });
    }
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let macroblock_height = usize::from(layout.coded_height) / 16;
    let macroblock_count = macroblock_width * macroblock_height;
    let address_index = usize::from(address);
    if address_index >= macroblock_count {
        return Err(FramePredictionReconstructionError {
            direction: None,
            error: InterMacroblockReconstructionError::AddressOutOfRange {
                address,
                macroblock_count,
            },
        });
    }

    match prediction {
        FramePrediction::Forward { reference, vector } => {
            let plans = checked_macroblock_prediction(
                layout,
                reference,
                address_index,
                vector,
                MotionDirection::Forward,
            )?;
            predict_macroblock_scalar(frame, reference, plans);
        }
        FramePrediction::Backward { reference, vector } => {
            let plans = checked_macroblock_prediction(
                layout,
                reference,
                address_index,
                vector,
                MotionDirection::Backward,
            )?;
            predict_macroblock_scalar(frame, reference, plans);
        }
        FramePrediction::Bidirectional {
            forward_reference,
            forward_vector,
            backward_reference,
            backward_vector,
        } => {
            let forward = checked_macroblock_prediction(
                layout,
                forward_reference,
                address_index,
                forward_vector,
                MotionDirection::Forward,
            )?;
            let backward = checked_macroblock_prediction(
                layout,
                backward_reference,
                address_index,
                backward_vector,
                MotionDirection::Backward,
            )?;
            average_macroblock_scalar(
                frame,
                forward_reference,
                forward,
                backward_reference,
                backward,
            );
        }
    }
    add_residual_blocks(layout, frame, address_index, residuals);
    Ok(())
}

#[derive(Clone, Copy)]
struct MacroblockPrediction {
    luma: PredictionBlock,
    cb: PredictionBlock,
    cr: PredictionBlock,
}

fn checked_macroblock_prediction(
    layout: FrameLayout,
    reference: &[u8],
    address: usize,
    vector: MotionVector,
    direction: MotionDirection,
) -> Result<MacroblockPrediction, FramePredictionReconstructionError> {
    if reference.len() < layout.allocation_len() {
        return Err(FramePredictionReconstructionError {
            direction: Some(direction),
            error: InterMacroblockReconstructionError::FrameTooShort {
                required: layout.allocation_len(),
                actual: reference.len(),
            },
        });
    }
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let row = address / macroblock_width;
    let column = address % macroblock_width;
    let luma = checked_prediction(
        0,
        column * 16,
        row * 16,
        16,
        16,
        usize::from(layout.coded_width),
        usize::from(layout.coded_height),
        layout.y_stride,
        0,
        vector,
    )
    .map_err(|error| FramePredictionReconstructionError {
        direction: Some(direction),
        error,
    })?;
    let chroma_vector = MotionVector {
        horizontal: vector.horizontal / 2,
        vertical: vector.vertical / 2,
    };
    let chroma_width = usize::from(layout.coded_width) / 2;
    let chroma_height = usize::from(layout.coded_height) / 2;
    let cb = checked_prediction(
        1,
        column * 8,
        row * 8,
        8,
        8,
        chroma_width,
        chroma_height,
        layout.chroma_stride,
        layout.cb_offset,
        chroma_vector,
    )
    .map_err(|error| FramePredictionReconstructionError {
        direction: Some(direction),
        error,
    })?;
    let cr = checked_prediction(
        2,
        column * 8,
        row * 8,
        8,
        8,
        chroma_width,
        chroma_height,
        layout.chroma_stride,
        layout.cr_offset,
        chroma_vector,
    )
    .map_err(|error| FramePredictionReconstructionError {
        direction: Some(direction),
        error,
    })?;
    Ok(MacroblockPrediction { luma, cb, cr })
}

#[derive(Clone, Copy)]
struct PredictionBlock {
    destination_origin: usize,
    source_origin: usize,
    stride: usize,
    width: usize,
    height: usize,
    half_horizontal: bool,
    half_vertical: bool,
}

#[allow(clippy::too_many_arguments)]
fn checked_prediction(
    plane: u8,
    destination_x: usize,
    destination_y: usize,
    width: usize,
    height: usize,
    plane_width: usize,
    plane_height: usize,
    stride: usize,
    plane_offset: usize,
    vector: MotionVector,
) -> Result<PredictionBlock, InterMacroblockReconstructionError> {
    let source_x = i32::try_from(destination_x).unwrap_or(i32::MAX)
        + i32::from(vector.horizontal).div_euclid(2);
    let source_y =
        i32::try_from(destination_y).unwrap_or(i32::MAX) + i32::from(vector.vertical).div_euclid(2);
    let half_horizontal = i32::from(vector.horizontal).rem_euclid(2) != 0;
    let half_vertical = i32::from(vector.vertical).rem_euclid(2) != 0;
    let source_right =
        source_x + i32::try_from(width).unwrap_or(i32::MAX) + i32::from(half_horizontal);
    let source_bottom =
        source_y + i32::try_from(height).unwrap_or(i32::MAX) + i32::from(half_vertical);
    if source_x < 0
        || source_y < 0
        || source_right > i32::try_from(plane_width).unwrap_or(i32::MAX)
        || source_bottom > i32::try_from(plane_height).unwrap_or(i32::MAX)
    {
        return Err(InterMacroblockReconstructionError::PredictionOutOfBounds {
            plane,
            source_x,
            source_y,
        });
    }
    let source_x = usize::try_from(source_x).expect("non-negative source x");
    let source_y = usize::try_from(source_y).expect("non-negative source y");
    Ok(PredictionBlock {
        destination_origin: plane_offset + destination_y * stride + destination_x,
        source_origin: plane_offset + source_y * stride + source_x,
        stride,
        width,
        height,
        half_horizontal,
        half_vertical,
    })
}

fn predict_halfpel_block_scalar(destination: &mut [u8], reference: &[u8], block: PredictionBlock) {
    for row in 0..block.height {
        for column in 0..block.width {
            let sample = prediction_sample(reference, block, row, column);
            destination[block.destination_origin + row * block.stride + column] =
                u8::try_from(sample).unwrap_or(u8::MAX);
        }
    }
}

fn prediction_sample(reference: &[u8], block: PredictionBlock, row: usize, column: usize) -> u16 {
    let source = block.source_origin + row * block.stride + column;
    let a = u16::from(reference[source]);
    match (block.half_horizontal, block.half_vertical) {
        (false, false) => a,
        (true, false) => (a + u16::from(reference[source + 1]) + 1) >> 1,
        (false, true) => (a + u16::from(reference[source + block.stride]) + 1) >> 1,
        (true, true) => {
            (a + u16::from(reference[source + 1])
                + u16::from(reference[source + block.stride])
                + u16::from(reference[source + block.stride + 1])
                + 2)
                >> 2
        }
    }
}

fn predict_macroblock_scalar(
    destination: &mut [u8],
    reference: &[u8],
    prediction: MacroblockPrediction,
) {
    predict_halfpel_block_scalar(destination, reference, prediction.luma);
    predict_halfpel_block_scalar(destination, reference, prediction.cb);
    predict_halfpel_block_scalar(destination, reference, prediction.cr);
}

fn average_macroblock_scalar(
    destination: &mut [u8],
    forward_reference: &[u8],
    forward: MacroblockPrediction,
    backward_reference: &[u8],
    backward: MacroblockPrediction,
) {
    for (forward_block, backward_block) in [
        (forward.luma, backward.luma),
        (forward.cb, backward.cb),
        (forward.cr, backward.cr),
    ] {
        debug_assert_eq!(
            forward_block.destination_origin,
            backward_block.destination_origin
        );
        debug_assert_eq!(forward_block.width, backward_block.width);
        debug_assert_eq!(forward_block.height, backward_block.height);
        for row in 0..forward_block.height {
            for column in 0..forward_block.width {
                let forward_sample =
                    prediction_sample(forward_reference, forward_block, row, column);
                let backward_sample =
                    prediction_sample(backward_reference, backward_block, row, column);
                let combined = (forward_sample + backward_sample + 1) >> 1;
                destination
                    [forward_block.destination_origin + row * forward_block.stride + column] =
                    u8::try_from(combined).unwrap_or(u8::MAX);
            }
        }
    }
}

fn add_residual_blocks(
    layout: FrameLayout,
    frame: &mut [u8],
    address: usize,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
) {
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let row = address / macroblock_width;
    let column = address % macroblock_width;
    let luma_origin = row * 16 * layout.y_stride + column * 16;
    for (block_index, block) in residuals[..4].iter().enumerate() {
        let origin = luma_origin + (block_index / 2) * 8 * layout.y_stride + (block_index % 2) * 8;
        add_residual_block(frame, origin, layout.y_stride, block);
    }
    let chroma_origin = row * 8 * layout.chroma_stride + column * 8;
    add_residual_block(
        frame,
        layout.cb_offset + chroma_origin,
        layout.chroma_stride,
        &residuals[4],
    );
    add_residual_block(
        frame,
        layout.cr_offset + chroma_origin,
        layout.chroma_stride,
        &residuals[5],
    );
}

fn add_residual_block(frame: &mut [u8], origin: usize, stride: usize, block: &SpatialBlock) {
    for (row, samples) in block.samples.as_chunks::<8>().0.iter().enumerate() {
        for (column, &residual) in samples.iter().enumerate() {
            let destination = &mut frame[origin + row * stride + column];
            *destination = u8::try_from((i16::from(*destination) + residual).clamp(0, 255))
                .unwrap_or_default();
        }
    }
}

pub(crate) fn validate_frame_len(
    layout: FrameLayout,
    frame_len: usize,
) -> Result<(), FrameStorageError> {
    if frame_len < layout.allocation_len() {
        return Err(FrameStorageError::FrameTooShort {
            required: layout.allocation_len(),
            actual: frame_len,
        });
    }
    Ok(())
}

fn write_block(frame: &mut [u8], origin: usize, stride: usize, block: &SpatialBlock) {
    for (row_index, source_row) in block
        .samples
        .as_chunks::<BLOCK_WIDTH>()
        .0
        .iter()
        .enumerate()
    {
        let destination_start = origin + row_index * stride;
        let destination_row = &mut frame[destination_start..destination_start + BLOCK_WIDTH];
        for (destination, &sample) in destination_row.iter_mut().zip(source_row.iter()) {
            *destination = saturate_sample(sample);
        }
    }
}

fn saturate_sample(sample: i16) -> u8 {
    u8::try_from(sample.clamp(0, 255)).unwrap_or_default()
}

#[cfg(test)]
mod motion_tests {
    use alloc::{vec, vec::Vec};

    use super::{
        FramePrediction, FramePredictionReconstructionError, InterMacroblockReconstructionError,
        reconstruct_frame_predicted_macroblock, reconstruct_inter_macroblock,
    };
    use crate::{
        AspectRatio, DecodeLimits, FrameLayout, FrameRate, IntraQuantizerMatrix,
        NonIntraQuantizerMatrix, SequenceParameters, SpatialBlock, StreamPosition,
        motion::{MotionDirection, MotionVector},
    };

    fn layout() -> FrameLayout {
        FrameLayout::for_sequence(
            SequenceParameters {
                position: StreamPosition::byte(0),
                width: 32,
                height: 32,
                bit_rate_value: 1,
                vbv_buffer_size_value: 1,
                intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
                non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
                aspect_ratio: AspectRatio::Ratio4By3,
                frame_rate: FrameRate::Fps25,
                frame_rate_extension_n: 0,
                frame_rate_extension_d: 0,
                low_delay: false,
            },
            DecodeLimits::default(),
        )
        .expect("32 by 32 fixture fits")
    }

    fn gradient_reference(layout: FrameLayout) -> Vec<u8> {
        let mut reference = vec![0_u8; layout.allocation_len()];
        for y in 0..usize::from(layout.coded_height) {
            for x in 0..usize::from(layout.coded_width) {
                reference[y * layout.y_stride + x] = u8::try_from(x + 10 * y).unwrap_or(u8::MAX);
            }
        }
        reference
    }

    #[test]
    fn scalar_kernel_matches_all_half_sample_phases_and_negative_flooring() {
        let layout = layout();
        let reference = gradient_reference(layout);
        let residuals = [SpatialBlock { samples: [0; 64] }; 6];
        for (vector, expected) in [
            (
                MotionVector {
                    horizontal: 0,
                    vertical: 0,
                },
                0,
            ),
            (
                MotionVector {
                    horizontal: 1,
                    vertical: 0,
                },
                1,
            ),
            (
                MotionVector {
                    horizontal: 0,
                    vertical: 1,
                },
                5,
            ),
            (
                MotionVector {
                    horizontal: 1,
                    vertical: 1,
                },
                6,
            ),
        ] {
            let mut frame = vec![0; layout.allocation_len()];
            reconstruct_inter_macroblock(layout, &mut frame, &reference, 0, vector, &residuals)
                .expect("positive half-sample taps fit the first macroblock");
            assert_eq!(frame[0], expected);
        }

        let mut frame = vec![0; layout.allocation_len()];
        reconstruct_inter_macroblock(
            layout,
            &mut frame,
            &reference,
            1,
            MotionVector {
                horizontal: -1,
                vertical: 0,
            },
            &residuals,
        )
        .expect("negative odd vector floors to source x 15");
        assert_eq!(frame[16], 16);
    }

    #[test]
    fn checked_prediction_rejects_an_edge_tap_before_writing() {
        let layout = layout();
        let reference = gradient_reference(layout);
        let residuals = [SpatialBlock { samples: [0; 64] }; 6];
        let mut frame = vec![0x5a; layout.allocation_len()];
        let original = frame.clone();
        assert!(matches!(
            reconstruct_inter_macroblock(
                layout,
                &mut frame,
                &reference,
                0,
                MotionVector {
                    horizontal: -1,
                    vertical: 0,
                },
                &residuals,
            ),
            Err(InterMacroblockReconstructionError::PredictionOutOfBounds {
                plane: 0,
                source_x: -1,
                source_y: 0,
            })
        ));
        assert_eq!(frame, original);
    }

    #[test]
    fn bidirectional_prediction_rounds_then_adds_residual() {
        let layout = layout();
        let forward = vec![10_u8; layout.allocation_len()];
        let backward = vec![11_u8; layout.allocation_len()];
        let residuals = [SpatialBlock { samples: [1; 64] }; 6];
        let mut frame = vec![0; layout.allocation_len()];

        reconstruct_frame_predicted_macroblock(
            layout,
            &mut frame,
            FramePrediction::Bidirectional {
                forward_reference: &forward,
                forward_vector: MotionVector::default(),
                backward_reference: &backward,
                backward_vector: MotionVector::default(),
            },
            0,
            &residuals,
        )
        .expect("both zero-vector prediction plans fit");

        assert_eq!(frame[0], 12, "(10 + 11) // 2 is 11, then residual is added");
        assert_eq!(frame[layout.cb_offset], 12);
        assert_eq!(frame[layout.cr_offset], 12);
    }

    #[test]
    fn bidirectional_prediction_interpolates_each_source_before_averaging() {
        let layout = layout();
        let mut forward = vec![0_u8; layout.allocation_len()];
        for row in 0..16 {
            forward[row * layout.y_stride + 1] = 1;
        }
        let backward = vec![0_u8; layout.allocation_len()];
        let residuals = [SpatialBlock { samples: [0; 64] }; 6];
        let mut frame = vec![0; layout.allocation_len()];

        reconstruct_frame_predicted_macroblock(
            layout,
            &mut frame,
            FramePrediction::Bidirectional {
                forward_reference: &forward,
                forward_vector: MotionVector {
                    horizontal: 1,
                    vertical: 0,
                },
                backward_reference: &backward,
                backward_vector: MotionVector::default(),
            },
            0,
            &residuals,
        )
        .expect("both prediction plans fit");

        // Forward interpolation rounds (0 + 1) / 2 to one first. Averaging
        // that result with backward zero then rounds to one again.
        assert_eq!(frame[0], 1);
    }

    #[test]
    fn validates_both_prediction_plans_before_writing() {
        let layout = layout();
        let forward = vec![10_u8; layout.allocation_len()];
        let backward = vec![11_u8; layout.allocation_len()];
        let residuals = [SpatialBlock { samples: [0; 64] }; 6];
        let mut frame = vec![0x5a; layout.allocation_len()];
        let original = frame.clone();

        assert!(matches!(
            reconstruct_frame_predicted_macroblock(
                layout,
                &mut frame,
                FramePrediction::Bidirectional {
                    forward_reference: &forward,
                    forward_vector: MotionVector::default(),
                    backward_reference: &backward,
                    backward_vector: MotionVector {
                        horizontal: -1,
                        vertical: 0,
                    },
                },
                0,
                &residuals,
            ),
            Err(FramePredictionReconstructionError {
                direction: Some(MotionDirection::Backward),
                error: InterMacroblockReconstructionError::PredictionOutOfBounds {
                    plane: 0,
                    source_x: -1,
                    source_y: 0,
                },
            })
        ));
        assert_eq!(frame, original);
    }
}
