//! Scalar 4:2:0 intra and predicted reconstruction from ITU-T H.262
//! (02/2000), clauses 6.1.3, 6.3.17, 7.6, and 7.6.8, including the
//! frame-picture field prediction, field-picture prediction through 16x8, and
//! field-DCT addressing described by Figures 6-10, 6-13, and 6-14.

use core::mem::MaybeUninit;

use crate::{
    DecodeProfileEvent, DecodeProfileStage, DecodeProfiler, FieldParity, FrameLayout,
    InverseDctKernel, SpatialBlock,
    motion::{MotionDirection, MotionVector},
};

const BLOCK_WIDTH: usize = 8;
const LUMA_BLOCKS: usize = 4;
const BLOCKS_PER_MACROBLOCK: usize = 6;

/// Stack storage that initializes only blocks selected by `coded_block_pattern`.
pub(crate) struct CodedResiduals {
    blocks: [MaybeUninit<SpatialBlock>; BLOCKS_PER_MACROBLOCK],
    indices: [u8; BLOCKS_PER_MACROBLOCK],
    len: u8,
}

impl CodedResiduals {
    pub(crate) const fn new() -> Self {
        Self {
            blocks: [const { MaybeUninit::uninit() }; BLOCKS_PER_MACROBLOCK],
            indices: [0; BLOCKS_PER_MACROBLOCK],
            len: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn push(&mut self, index: usize, block: SpatialBlock) {
        debug_assert!(index < BLOCKS_PER_MACROBLOCK);
        let position = usize::from(self.len);
        debug_assert!(position < BLOCKS_PER_MACROBLOCK);
        self.blocks[position].write(block);
        self.indices[position] = u8::try_from(index).expect("macroblock block index fits u8");
        self.len += 1;
    }

    pub(crate) fn push_transformed<Idct: InverseDctKernel>(
        &mut self,
        index: usize,
        coefficients: &[i16; 64],
        dc_only: bool,
        idct: &mut Idct,
    ) {
        debug_assert!(index < BLOCKS_PER_MACROBLOCK);
        let position = usize::from(self.len);
        debug_assert!(position < BLOCKS_PER_MACROBLOCK);
        let output = &mut self.blocks[position];
        if dc_only {
            idct.transform_non_intra_dc_only_coefficients_into(coefficients, output);
        } else {
            idct.transform_non_intra_coefficients_into(coefficients, output);
        }
        self.indices[position] = u8::try_from(index).expect("macroblock block index fits u8");
        self.len += 1;
    }

    fn get(&self, position: usize) -> (usize, &SpatialBlock) {
        debug_assert!(position < usize::from(self.len));
        let index = usize::from(self.indices[position]);
        // SAFETY: `push` initializes entries in increasing order before
        // incrementing `len`; callers are bounded by that initialized prefix.
        #[allow(unsafe_code)]
        let block = unsafe { self.blocks[position].assume_init_ref() };
        (index, block)
    }

    fn len(&self) -> usize {
        usize::from(self.len)
    }
}

#[cfg(test)]
mod coded_residual_tests {
    use super::{CodedResiduals, SpatialBlock};

    #[test]
    fn visits_only_initialized_blocks_in_coded_order() {
        let mut residuals = CodedResiduals::new();
        residuals.push(0, SpatialBlock { samples: [3; 64] });
        residuals.push(4, SpatialBlock { samples: [-7; 64] });

        assert_eq!(residuals.len(), 2);
        let (first_index, first) = residuals.get(0);
        assert_eq!(first_index, 0);
        assert_eq!(first.samples, [3; 64]);
        let (second_index, second) = residuals.get(1);
        assert_eq!(second_index, 4);
        assert_eq!(second.samples, [-7; 64]);
    }
}

/// Vertical organisation of the four luma residual or intra blocks in a frame
/// picture macroblock. Chroma blocks remain frame organised for 4:2:0.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LumaDctType {
    Frame,
    Field,
}

#[derive(Clone, Copy)]
pub(crate) enum ResidualBlocks<'a> {
    Dense {
        blocks: &'a [SpatialBlock; BLOCKS_PER_MACROBLOCK],
        coded_block_pattern: Option<u8>,
    },
    Coded(&'a CodedResiduals),
}

/// One field-format motion vector and its selected reference-field parity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FieldMotion {
    pub source: FieldParity,
    pub vector: MotionVector,
}

/// The two field predictions that reconstruct one frame-picture macroblock for
/// a single temporal direction.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FieldPrediction<'a> {
    pub reference: &'a [u8],
    pub top: FieldMotion,
    pub bottom: FieldMotion,
}

/// One or both temporal directions for field-based prediction in a frame
/// picture. Each direction independently selects a source field for each
/// destination field.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FieldBasedFramePrediction<'a> {
    Forward(FieldPrediction<'a>),
    Backward(FieldPrediction<'a>),
    Bidirectional {
        forward: FieldPrediction<'a>,
        backward: FieldPrediction<'a>,
    },
    /// Dual-prime average of same- and opposite-parity forward predictions.
    DualPrime {
        same: FieldPrediction<'a>,
        opposite: FieldPrediction<'a>,
    },
}

/// Reference storage selected by one field-picture motion vector.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FieldPictureReference<'a> {
    External(&'a [u8]),
    CurrentFirstField,
}

/// One reference selection and vector for a field-picture region.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FieldPictureMotion<'a> {
    pub reference: FieldPictureReference<'a>,
    pub source: FieldParity,
    pub vector: MotionVector,
}

/// One-vector or upper/lower 16x8 prediction for one temporal direction.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FieldPictureDirection<'a> {
    Field(FieldPictureMotion<'a>),
    SixteenByEight([FieldPictureMotion<'a>; 2]),
}

/// One or two temporal predictions for a field-picture macroblock.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FieldPicturePrediction<'a> {
    Forward(FieldPictureDirection<'a>),
    Backward(FieldPictureDirection<'a>),
    Bidirectional {
        forward: FieldPictureDirection<'a>,
        backward: FieldPictureDirection<'a>,
    },
    /// Dual-prime average of same- and opposite-parity forward predictions.
    DualPrime {
        same: FieldPictureDirection<'a>,
        opposite: FieldPictureDirection<'a>,
    },
}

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

/// One or both temporal sources for a frame-predicted macroblock.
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

/// A checked rectangular prediction plan passed to a motion-compensation
/// kernel after all source and destination bounds have been validated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PredictionBlock {
    /// First destination byte in the frame allocation.
    pub destination_origin: usize,
    /// First source byte in the reference allocation.
    pub source_origin: usize,
    /// Byte stride shared by source and destination rows.
    pub stride: usize,
    /// Number of samples in each row; eight or sixteen for 4:2:0 frame pictures.
    pub width: usize,
    /// Number of rows in the prediction region.
    pub height: usize,
    /// Whether each output uses the source sample immediately to its right.
    pub half_horizontal: bool,
    /// Whether each output uses the source sample immediately below it.
    pub half_vertical: bool,
}

/// Platform policy for checked inter-picture reconstruction kernels.
///
/// Implementations receive only plans that the portable reconstruction layer
/// has already validated. They must implement the rounding rules from H.262
/// clauses 7.6.4, 7.6.7.1, and 7.6.8 exactly. Architecture-specific and unsafe
/// code stays outside the portable codec crate.
pub trait MotionCompensationKernel {
    /// Writes one integer- or half-sample prediction block.
    fn predict(&mut self, destination: &mut [u8], reference: &[u8], block: PredictionBlock);

    /// Combines two independently interpolated predictions, rounding upward.
    fn average(
        &mut self,
        destination: &mut [u8],
        forward_reference: &[u8],
        forward: PredictionBlock,
        backward_reference: &[u8],
        backward: PredictionBlock,
    );

    /// Samples a prediction into a destination with an independent row stride.
    /// `block.stride` describes the source; `stride` describes the destination.
    /// When `average` is true, combines the prediction with the existing destination,
    /// rounding upward. The caller validates both regions before this call.
    fn predict_strided(
        &mut self,
        destination: &mut [u8],
        stride: usize,
        reference: &[u8],
        block: PredictionBlock,
        average: bool,
    ) {
        predict_strided_block(reference, block, destination, stride, average);
    }

    /// Writes the luma, Cb, and Cr prediction blocks for one macroblock.
    fn predict_macroblock(
        &mut self,
        destination: &mut [u8],
        reference: &[u8],
        blocks: [PredictionBlock; 3],
    ) {
        for block in blocks {
            self.predict(destination, reference, block);
        }
    }

    /// Combines the three forward/backward prediction-block pairs for one
    /// macroblock.
    fn average_macroblock(
        &mut self,
        destination: &mut [u8],
        forward_reference: &[u8],
        forward: [PredictionBlock; 3],
        backward_reference: &[u8],
        backward: [PredictionBlock; 3],
    ) {
        for (forward_block, backward_block) in forward.into_iter().zip(backward) {
            self.average(
                destination,
                forward_reference,
                forward_block,
                backward_reference,
                backward_block,
            );
        }
    }

    /// Adds one signed 8-by-8 spatial residual block with unsigned saturation.
    ///
    /// The portable layer has already checked the destination geometry. The
    /// default preserves the scalar correctness reference for platform kernels
    /// that only specialize prediction.
    fn add_residual_block(
        &mut self,
        destination: &mut [u8],
        origin: usize,
        stride: usize,
        residual: &SpatialBlock,
    ) {
        add_residual_block_samples(destination, origin, stride, residual);
    }
}

/// Portable scalar motion-compensation correctness reference.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScalarMotionCompensation;

impl MotionCompensationKernel for ScalarMotionCompensation {
    #[inline]
    fn predict(&mut self, destination: &mut [u8], reference: &[u8], block: PredictionBlock) {
        predict_halfpel_block(destination, reference, block);
    }

    #[inline]
    fn average(
        &mut self,
        destination: &mut [u8],
        forward_reference: &[u8],
        forward: PredictionBlock,
        backward_reference: &[u8],
        backward: PredictionBlock,
    ) {
        average_prediction_block(
            destination,
            forward_reference,
            forward,
            backward_reference,
            backward,
        );
    }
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

/// Reconstructs and places one frame-DCT 4:2:0 intra macroblock.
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
    reconstruct_intra_macroblock_with_dct_type(layout, frame, address, blocks, LumaDctType::Frame)
}

/// Reconstructs an intra macroblock using frame- or field-organised luma block
/// placement. H.262 Figure 6-14 assigns blocks zero and one to the top field
/// and blocks two and three to the bottom field. The two 4:2:0 chroma blocks
/// remain frame organised in either mode.
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
pub(crate) fn reconstruct_intra_macroblock_with_dct_type(
    layout: FrameLayout,
    frame: &mut [u8],
    address: u16,
    blocks: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    dct_type: LumaDctType,
) -> Result<(), IntraMacroblockReconstructionError> {
    reconstruct_intra_macroblock_with_kernel(
        layout,
        frame,
        address,
        blocks,
        dct_type,
        &mut crate::ScalarInverseDct,
    )
}

pub(crate) fn reconstruct_intra_macroblock_with_kernel<Idct: crate::InverseDctKernel>(
    layout: FrameLayout,
    frame: &mut [u8],
    address: u16,
    blocks: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    dct_type: LumaDctType,
    idct: &mut Idct,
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
    let mut origins = [0_usize; BLOCKS_PER_MACROBLOCK];
    let mut strides = [0_usize; BLOCKS_PER_MACROBLOCK];
    for block_index in 0..LUMA_BLOCKS {
        let block_column = block_index % 2;
        let (origin, stride) = match dct_type {
            LumaDctType::Frame => (
                luma_origin
                    + (block_index / 2) * BLOCK_WIDTH * layout.y_stride
                    + block_column * BLOCK_WIDTH,
                layout.y_stride,
            ),
            LumaDctType::Field => (
                luma_origin + (block_index / 2) * layout.y_stride + block_column * BLOCK_WIDTH,
                2 * layout.y_stride,
            ),
        };
        origins[block_index] = origin;
        strides[block_index] = stride;
    }

    let chroma_origin =
        macroblock_row * BLOCK_WIDTH * layout.chroma_stride + macroblock_column * BLOCK_WIDTH;
    origins[4] = layout.cb_offset + chroma_origin;
    origins[5] = layout.cr_offset + chroma_origin;
    strides[4] = layout.chroma_stride;
    strides[5] = layout.chroma_stride;
    let placements = core::array::from_fn(|index| (origins[index], strides[index], &blocks[index]));
    idct.write_intra_macroblock(frame, &placements);

    Ok(())
}

/// Places one field-picture intra macroblock into its parity lines of a full
/// frame allocation. Addresses are in field-picture coordinates.
#[allow(dead_code)]
pub(crate) fn reconstruct_intra_field_macroblock(
    layout: FrameLayout,
    frame: &mut [u8],
    address: u16,
    blocks: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    parity: FieldParity,
) -> Result<(), IntraMacroblockReconstructionError> {
    reconstruct_intra_field_macroblock_with_kernel(
        layout,
        frame,
        address,
        blocks,
        parity,
        &mut crate::ScalarInverseDct,
    )
}

pub(crate) fn reconstruct_intra_field_macroblock_with_kernel<Idct: crate::InverseDctKernel>(
    layout: FrameLayout,
    frame: &mut [u8],
    address: u16,
    blocks: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    parity: FieldParity,
    idct: &mut Idct,
) -> Result<(), IntraMacroblockReconstructionError> {
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let macroblock_height = usize::from(layout.coded_height) / 32;
    let macroblock_count = macroblock_width * macroblock_height;
    let address_index = usize::from(address);
    if address_index >= macroblock_count {
        return Err(IntraMacroblockReconstructionError::AddressOutOfRange {
            address,
            macroblock_count,
        });
    }
    validate_frame_len(layout, frame.len())?;

    let field_offset = match parity {
        FieldParity::Top => 0,
        FieldParity::Bottom => 1,
    };
    let macroblock_row = address_index / macroblock_width;
    let macroblock_column = address_index % macroblock_width;
    let luma_origin =
        (macroblock_row * 32 + field_offset) * layout.y_stride + macroblock_column * 16;
    let mut origins = [0_usize; BLOCKS_PER_MACROBLOCK];
    let mut strides = [0_usize; BLOCKS_PER_MACROBLOCK];
    for block_index in 0..LUMA_BLOCKS {
        origins[block_index] = luma_origin
            + (block_index / 2) * 16 * layout.y_stride
            + (block_index % 2) * BLOCK_WIDTH;
        strides[block_index] = 2 * layout.y_stride;
    }

    let chroma_origin = (macroblock_row * 16 + field_offset) * layout.chroma_stride
        + macroblock_column * BLOCK_WIDTH;
    origins[4] = layout.cb_offset + chroma_origin;
    origins[5] = layout.cr_offset + chroma_origin;
    strides[4] = 2 * layout.chroma_stride;
    strides[5] = 2 * layout.chroma_stride;
    let placements = core::array::from_fn(|index| (origins[index], strides[index], &blocks[index]));
    idct.write_intra_macroblock(frame, &placements);
    Ok(())
}

/// Reconstructs one frame-predicted 4:2:0 macroblock with the
/// scalar half-sample kernel, then adds six spatial residual blocks.
///
/// # Errors
///
/// Validates both frames, the macroblock address, and every source tap before
/// mutating the destination.
#[cfg(test)]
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

    predict_halfpel_block(frame, reference, luma);
    predict_halfpel_block(frame, reference, cb);
    predict_halfpel_block(frame, reference, cr);
    add_residual_blocks(
        layout,
        frame,
        address_index,
        residuals,
        LumaDctType::Frame,
        None,
        &mut ScalarMotionCompensation,
    );
    Ok(())
}

/// Reconstructs one B-picture macroblock from one or two frame
/// predictions, then adds six spatial residual blocks.
///
/// H.262 (02/2000), clauses 7.6.4, 7.6.7.1, and 7.6.8 require each temporal
/// prediction to be interpolated independently, bidirectional samples to be
/// rounded to nearest, and residuals to be added only to the combined result.
/// Every source tap for every active direction is checked before the first
/// destination sample is written.
#[cfg(test)]
pub(crate) fn reconstruct_frame_predicted_macroblock(
    layout: FrameLayout,
    frame: &mut [u8],
    prediction: FramePrediction<'_>,
    address: u16,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
) -> Result<(), FramePredictionReconstructionError> {
    reconstruct_frame_predicted_macroblock_with_dct_type(
        layout,
        frame,
        prediction,
        address,
        residuals,
        LumaDctType::Frame,
    )
}

/// Reconstructs a frame-predicted macroblock and places luma residuals using
/// either frame- or field-DCT organisation.
#[allow(dead_code)]
pub(crate) fn reconstruct_frame_predicted_macroblock_with_dct_type(
    layout: FrameLayout,
    frame: &mut [u8],
    prediction: FramePrediction<'_>,
    address: u16,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    dct_type: LumaDctType,
) -> Result<(), FramePredictionReconstructionError> {
    reconstruct_frame_predicted_macroblock_with_kernel(
        layout,
        frame,
        prediction,
        address,
        residuals,
        dct_type,
        &mut ScalarMotionCompensation,
    )
}

/// Reconstructs a checked frame-predicted macroblock with a caller-selected
/// motion-compensation kernel.
pub(crate) fn reconstruct_frame_predicted_macroblock_with_kernel<
    Kernel: MotionCompensationKernel,
>(
    layout: FrameLayout,
    frame: &mut [u8],
    prediction: FramePrediction<'_>,
    address: u16,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    dct_type: LumaDctType,
    kernel: &mut Kernel,
) -> Result<(), FramePredictionReconstructionError> {
    reconstruct_frame_predicted_macroblock_profiled(
        layout,
        frame,
        prediction,
        address,
        ResidualBlocks::Dense {
            blocks: residuals,
            coded_block_pattern: None,
        },
        dct_type,
        kernel,
        &mut crate::NoopDecodeProfiler,
    )
}

/// Reconstructs a checked frame-predicted macroblock with nested cycle-stage
/// boundaries supplied by the caller.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
pub(crate) fn reconstruct_frame_predicted_macroblock_profiled<
    Kernel: MotionCompensationKernel,
    Profiler: DecodeProfiler,
>(
    layout: FrameLayout,
    frame: &mut [u8],
    prediction: FramePrediction<'_>,
    address: u16,
    residuals: ResidualBlocks<'_>,
    dct_type: LumaDctType,
    kernel: &mut Kernel,
    profiler: &mut Profiler,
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

    let coded_blocks = match residuals {
        ResidualBlocks::Dense {
            coded_block_pattern,
            ..
        } => coded_block_pattern.map_or(6, |pattern| {
            u8::try_from(pattern.count_ones()).expect("coded block count fits in u8")
        }),
        ResidualBlocks::Coded(blocks) => {
            u8::try_from(blocks.len()).expect("coded block count fits in u8")
        }
    };
    profiler
        .inter_macroblock_residual_density(coded_blocks, matches!(dct_type, LumaDctType::Field));

    match prediction {
        FramePrediction::Forward { reference, vector } => {
            profiler.event(DecodeProfileEvent::InterUnidirectionalMacroblock);
            profiler.begin(DecodeProfileStage::InterPredictionPlanning);
            let plans = checked_macroblock_prediction(
                layout,
                reference,
                address_index,
                vector,
                MotionDirection::Forward,
            );
            profiler.end(DecodeProfileStage::InterPredictionPlanning);
            let plans = plans?;
            profile_prediction_phases(profiler, &plans);
            profiler.begin(DecodeProfileStage::InterPredictionKernel);
            predict_macroblock_with_kernel(frame, reference, plans, kernel);
            profiler.end(DecodeProfileStage::InterPredictionKernel);
        }
        FramePrediction::Backward { reference, vector } => {
            profiler.event(DecodeProfileEvent::InterUnidirectionalMacroblock);
            profiler.begin(DecodeProfileStage::InterPredictionPlanning);
            let plans = checked_macroblock_prediction(
                layout,
                reference,
                address_index,
                vector,
                MotionDirection::Backward,
            );
            profiler.end(DecodeProfileStage::InterPredictionPlanning);
            let plans = plans?;
            profile_prediction_phases(profiler, &plans);
            profiler.begin(DecodeProfileStage::InterPredictionKernel);
            predict_macroblock_with_kernel(frame, reference, plans, kernel);
            profiler.end(DecodeProfileStage::InterPredictionKernel);
        }
        FramePrediction::Bidirectional {
            forward_reference,
            forward_vector,
            backward_reference,
            backward_vector,
        } => {
            profiler.event(DecodeProfileEvent::InterBidirectionalMacroblock);
            profiler.begin(DecodeProfileStage::InterPredictionPlanning);
            let plans = (|| {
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
                Ok::<_, FramePredictionReconstructionError>((forward, backward))
            })();
            profiler.end(DecodeProfileStage::InterPredictionPlanning);
            let (forward, backward) = plans?;
            profile_prediction_phases(profiler, &forward);
            profile_prediction_phases(profiler, &backward);
            profiler.begin(DecodeProfileStage::InterPredictionKernel);
            average_macroblock_with_kernel(
                frame,
                forward_reference,
                forward,
                backward_reference,
                backward,
                kernel,
            );
            profiler.end(DecodeProfileStage::InterPredictionKernel);
        }
    }
    profiler.begin(DecodeProfileStage::InterResidualAddition);
    match residuals {
        ResidualBlocks::Dense {
            blocks,
            coded_block_pattern,
        } => add_residual_blocks(
            layout,
            frame,
            address_index,
            blocks,
            dct_type,
            coded_block_pattern,
            kernel,
        ),
        ResidualBlocks::Coded(blocks) => {
            add_coded_residual_blocks(layout, frame, address_index, blocks, dct_type, kernel);
        }
    }
    profiler.end(DecodeProfileStage::InterResidualAddition);
    Ok(())
}

// This event-only helper is instantiated with the no-op profiler in release
// firmware. Keeping it inline lets LLVM erase the complete phase accounting
// path from the measured decoder.
#[allow(clippy::inline_always)]
#[inline(always)]
fn profile_prediction_phases<Profiler: DecodeProfiler>(
    profiler: &mut Profiler,
    plans: &MacroblockPrediction,
) {
    for plan in [plans.luma, plans.cb, plans.cr] {
        profiler.event(match (plan.half_horizontal, plan.half_vertical) {
            (false, false) => DecodeProfileEvent::InterPredictionIntegerPhase,
            (true, false) => DecodeProfileEvent::InterPredictionHorizontalPhase,
            (false, true) => DecodeProfileEvent::InterPredictionVerticalPhase,
            (true, true) => DecodeProfileEvent::InterPredictionDiagonalPhase,
        });
    }
}

/// Reconstructs one frame-picture macroblock using field-based prediction.
///
/// Luma predictions are two 16-by-8 field regions. For 4:2:0, chroma
/// predictions are two 8-by-4 field regions after each signed vector component
/// is divided by two with truncation toward zero. A doubled plane stride keeps
/// vertical integer and half-sample taps within the selected field. All plans
/// for all active directions are validated before the destination is changed.
#[cfg(test)]
pub(crate) fn reconstruct_field_predicted_frame_macroblock(
    layout: FrameLayout,
    frame: &mut [u8],
    prediction: FieldBasedFramePrediction<'_>,
    address: u16,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    dct_type: LumaDctType,
) -> Result<(), FramePredictionReconstructionError> {
    reconstruct_field_predicted_frame_macroblock_with_kernel(
        layout,
        frame,
        prediction,
        address,
        ResidualBlocks::Dense {
            blocks: residuals,
            coded_block_pattern: None,
        },
        dct_type,
        &mut ScalarMotionCompensation,
    )
}

#[allow(clippy::too_many_lines)]
pub(crate) fn reconstruct_field_predicted_frame_macroblock_with_kernel<
    Kernel: MotionCompensationKernel,
>(
    layout: FrameLayout,
    frame: &mut [u8],
    prediction: FieldBasedFramePrediction<'_>,
    address: u16,
    residuals: ResidualBlocks<'_>,
    dct_type: LumaDctType,
    kernel: &mut Kernel,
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
        FieldBasedFramePrediction::Forward(prediction) => {
            let plans = checked_field_macroblock_prediction(
                layout,
                prediction,
                address_index,
                MotionDirection::Forward,
            )?;
            predict_field_macroblock(frame, prediction.reference, &plans, kernel);
        }
        FieldBasedFramePrediction::Backward(prediction) => {
            let plans = checked_field_macroblock_prediction(
                layout,
                prediction,
                address_index,
                MotionDirection::Backward,
            )?;
            predict_field_macroblock(frame, prediction.reference, &plans, kernel);
        }
        FieldBasedFramePrediction::Bidirectional { forward, backward } => {
            let forward_plans = checked_field_macroblock_prediction(
                layout,
                forward,
                address_index,
                MotionDirection::Forward,
            )?;
            let backward_plans = checked_field_macroblock_prediction(
                layout,
                backward,
                address_index,
                MotionDirection::Backward,
            )?;
            average_field_macroblock(
                frame,
                forward.reference,
                &forward_plans,
                backward.reference,
                &backward_plans,
                kernel,
            );
        }
        FieldBasedFramePrediction::DualPrime { same, opposite } => {
            let same_plans = checked_field_macroblock_prediction(
                layout,
                same,
                address_index,
                MotionDirection::Forward,
            )?;
            let opposite_plans = checked_field_macroblock_prediction(
                layout,
                opposite,
                address_index,
                MotionDirection::Forward,
            )?;
            average_field_macroblock(
                frame,
                same.reference,
                &same_plans,
                opposite.reference,
                &opposite_plans,
                kernel,
            );
        }
    }
    match residuals {
        ResidualBlocks::Dense {
            blocks,
            coded_block_pattern,
        } => add_residual_blocks(
            layout,
            frame,
            address_index,
            blocks,
            dct_type,
            coded_block_pattern,
            kernel,
        ),
        ResidualBlocks::Coded(blocks) => {
            add_coded_residual_blocks(layout, frame, address_index, blocks, dct_type, kernel);
        }
    }
    Ok(())
}

/// Reconstructs one field-picture macroblock. Predictions are first sampled
/// into a fixed 384-byte macroblock scratch, so a second field may safely read
/// the current frame's already reconstructed first field without aliasing the
/// mutable destination.
pub(crate) fn reconstruct_field_picture_macroblock<Kernel: MotionCompensationKernel>(
    layout: FrameLayout,
    frame: &mut [u8],
    destination: FieldParity,
    prediction: FieldPicturePrediction<'_>,
    address: u16,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    kernel: &mut Kernel,
) -> Result<(), FramePredictionReconstructionError> {
    validate_frame_len(layout, frame.len()).map_err(|error| {
        FramePredictionReconstructionError {
            direction: None,
            error: match error {
                FrameStorageError::FrameTooShort { required, actual } => {
                    InterMacroblockReconstructionError::FrameTooShort { required, actual }
                }
            },
        }
    })?;
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let macroblock_height = usize::from(layout.coded_height) / 32;
    let address_index = usize::from(address);
    if address_index >= macroblock_width * macroblock_height {
        return Err(FramePredictionReconstructionError {
            direction: None,
            error: InterMacroblockReconstructionError::AddressOutOfRange {
                address,
                macroblock_count: macroblock_width * macroblock_height,
            },
        });
    }

    let mut scratch = [0_u8; 384];
    match prediction {
        FieldPicturePrediction::Forward(direction) => sample_field_picture_direction(
            layout,
            frame,
            destination,
            address_index,
            direction,
            MotionDirection::Forward,
            &mut scratch,
            false,
            kernel,
        )?,
        FieldPicturePrediction::Backward(direction) => sample_field_picture_direction(
            layout,
            frame,
            destination,
            address_index,
            direction,
            MotionDirection::Backward,
            &mut scratch,
            false,
            kernel,
        )?,
        FieldPicturePrediction::Bidirectional { forward, backward } => {
            sample_field_picture_direction(
                layout,
                frame,
                destination,
                address_index,
                forward,
                MotionDirection::Forward,
                &mut scratch,
                false,
                kernel,
            )?;
            sample_field_picture_direction(
                layout,
                frame,
                destination,
                address_index,
                backward,
                MotionDirection::Backward,
                &mut scratch,
                true,
                kernel,
            )?;
        }
        FieldPicturePrediction::DualPrime { same, opposite } => {
            sample_field_picture_direction(
                layout,
                frame,
                destination,
                address_index,
                same,
                MotionDirection::Forward,
                &mut scratch,
                false,
                kernel,
            )?;
            sample_field_picture_direction(
                layout,
                frame,
                destination,
                address_index,
                opposite,
                MotionDirection::Forward,
                &mut scratch,
                true,
                kernel,
            )?;
        }
    }
    write_field_picture_scratch(layout, frame, destination, address_index, &scratch);
    add_field_picture_residuals(layout, frame, destination, address_index, residuals, kernel);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn sample_field_picture_direction<Kernel: MotionCompensationKernel>(
    layout: FrameLayout,
    current: &[u8],
    destination: FieldParity,
    address: usize,
    direction: FieldPictureDirection<'_>,
    motion_direction: MotionDirection,
    scratch: &mut [u8; 384],
    average: bool,
    kernel: &mut Kernel,
) -> Result<(), FramePredictionReconstructionError> {
    match direction {
        FieldPictureDirection::Field(motion) => sample_field_picture_region(
            layout,
            current,
            destination,
            address,
            motion,
            0,
            16,
            motion_direction,
            scratch,
            average,
            kernel,
        ),
        FieldPictureDirection::SixteenByEight(motions) => {
            for (region, motion) in motions.into_iter().enumerate() {
                sample_field_picture_region(
                    layout,
                    current,
                    destination,
                    address,
                    motion,
                    region * 8,
                    8,
                    motion_direction,
                    scratch,
                    average,
                    kernel,
                )?;
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sample_field_picture_region<Kernel: MotionCompensationKernel>(
    layout: FrameLayout,
    current: &[u8],
    destination: FieldParity,
    address: usize,
    motion: FieldPictureMotion<'_>,
    region_y: usize,
    region_height: usize,
    direction: MotionDirection,
    scratch: &mut [u8; 384],
    average: bool,
    kernel: &mut Kernel,
) -> Result<(), FramePredictionReconstructionError> {
    let reference = match motion.reference {
        FieldPictureReference::External(reference) => reference,
        FieldPictureReference::CurrentFirstField => current,
    };
    if reference.len() < layout.allocation_len() {
        return Err(FramePredictionReconstructionError {
            direction: Some(direction),
            error: InterMacroblockReconstructionError::FrameTooShort {
                required: layout.allocation_len(),
                actual: reference.len(),
            },
        });
    }
    let width = usize::from(layout.coded_width) / 16;
    let row = address / width;
    let column = address % width;
    let mut luma = checked_strided_prediction(
        0,
        column * 16,
        row * 16 + region_y,
        16,
        region_height,
        usize::from(layout.coded_width),
        usize::from(layout.coded_height) / 2,
        2 * layout.y_stride,
        field_plane_offset(0, layout.y_stride, destination),
        field_plane_offset(0, layout.y_stride, motion.source),
        motion.vector,
    )
    .map_err(|error| FramePredictionReconstructionError {
        direction: Some(direction),
        error,
    })?;
    let chroma_vector = MotionVector {
        horizontal: motion.vector.horizontal / 2,
        vertical: motion.vector.vertical / 2,
    };
    let chroma_y = row * 8 + region_y / 2;
    let chroma_height = region_height / 2;
    let mut cb = checked_strided_prediction(
        1,
        column * 8,
        chroma_y,
        8,
        chroma_height,
        usize::from(layout.coded_width) / 2,
        usize::from(layout.coded_height) / 4,
        2 * layout.chroma_stride,
        field_plane_offset(layout.cb_offset, layout.chroma_stride, destination),
        field_plane_offset(layout.cb_offset, layout.chroma_stride, motion.source),
        chroma_vector,
    )
    .map_err(|error| FramePredictionReconstructionError {
        direction: Some(direction),
        error,
    })?;
    let mut cr = checked_strided_prediction(
        2,
        column * 8,
        chroma_y,
        8,
        chroma_height,
        usize::from(layout.coded_width) / 2,
        usize::from(layout.coded_height) / 4,
        2 * layout.chroma_stride,
        field_plane_offset(layout.cr_offset, layout.chroma_stride, destination),
        field_plane_offset(layout.cr_offset, layout.chroma_stride, motion.source),
        chroma_vector,
    )
    .map_err(|error| FramePredictionReconstructionError {
        direction: Some(direction),
        error,
    })?;
    luma.destination_origin = region_y * 16;
    cb.destination_origin = 256 + (region_y / 2) * 8;
    cr.destination_origin = 320 + (region_y / 2) * 8;
    kernel.predict_strided(scratch, 16, reference, luma, average);
    kernel.predict_strided(scratch, 8, reference, cb, average);
    kernel.predict_strided(scratch, 8, reference, cr, average);
    Ok(())
}

fn predict_strided_block(
    reference: &[u8],
    block: PredictionBlock,
    scratch: &mut [u8],
    stride: usize,
    average: bool,
) {
    for row in 0..block.height {
        for column in 0..block.width {
            let sample =
                u8::try_from(prediction_sample(reference, block, row, column)).unwrap_or(u8::MAX);
            let destination = &mut scratch[block.destination_origin + row * stride + column];
            *destination = if average {
                u8::try_from((u16::from(*destination) + u16::from(sample) + 1) >> 1)
                    .unwrap_or(u8::MAX)
            } else {
                sample
            };
        }
    }
}

fn write_field_picture_scratch(
    layout: FrameLayout,
    frame: &mut [u8],
    parity: FieldParity,
    address: usize,
    scratch: &[u8; 384],
) {
    let width = usize::from(layout.coded_width) / 16;
    let row = address / width;
    let column = address % width;
    let parity_offset = usize::from(parity == FieldParity::Bottom);
    let luma_origin = (row * 32 + parity_offset) * layout.y_stride + column * 16;
    for y in 0..16 {
        let target = luma_origin + y * 2 * layout.y_stride;
        frame[target..target + 16].copy_from_slice(&scratch[y * 16..y * 16 + 16]);
    }
    let chroma_origin = (row * 16 + parity_offset) * layout.chroma_stride + column * 8;
    for y in 0..8 {
        let target = chroma_origin + y * 2 * layout.chroma_stride;
        frame[layout.cb_offset + target..layout.cb_offset + target + 8]
            .copy_from_slice(&scratch[256 + y * 8..256 + y * 8 + 8]);
        frame[layout.cr_offset + target..layout.cr_offset + target + 8]
            .copy_from_slice(&scratch[320 + y * 8..320 + y * 8 + 8]);
    }
}

fn add_field_picture_residuals<Kernel: MotionCompensationKernel>(
    layout: FrameLayout,
    frame: &mut [u8],
    parity: FieldParity,
    address: usize,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    kernel: &mut Kernel,
) {
    let width = usize::from(layout.coded_width) / 16;
    let row = address / width;
    let column = address % width;
    let parity_offset = usize::from(parity == FieldParity::Bottom);
    let luma_origin = (row * 32 + parity_offset) * layout.y_stride + column * 16;
    for (index, block) in residuals[..4].iter().enumerate() {
        let origin = luma_origin + (index / 2) * 16 * layout.y_stride + (index % 2) * BLOCK_WIDTH;
        add_known_residual_block(frame, origin, 2 * layout.y_stride, block, false, kernel);
    }
    let chroma_origin = (row * 16 + parity_offset) * layout.chroma_stride + column * BLOCK_WIDTH;
    add_known_residual_block(
        frame,
        layout.cb_offset + chroma_origin,
        2 * layout.chroma_stride,
        &residuals[4],
        false,
        kernel,
    );
    add_known_residual_block(
        frame,
        layout.cr_offset + chroma_origin,
        2 * layout.chroma_stride,
        &residuals[5],
        false,
        kernel,
    );
}

#[derive(Clone, Copy)]
struct MacroblockPrediction {
    luma: PredictionBlock,
    cb: PredictionBlock,
    cr: PredictionBlock,
}

#[derive(Clone, Copy)]
struct FieldMacroblockPrediction {
    top: MacroblockPrediction,
    bottom: MacroblockPrediction,
}

fn checked_field_macroblock_prediction(
    layout: FrameLayout,
    prediction: FieldPrediction<'_>,
    address: usize,
    direction: MotionDirection,
) -> Result<FieldMacroblockPrediction, FramePredictionReconstructionError> {
    if prediction.reference.len() < layout.allocation_len() {
        return Err(FramePredictionReconstructionError {
            direction: Some(direction),
            error: InterMacroblockReconstructionError::FrameTooShort {
                required: layout.allocation_len(),
                actual: prediction.reference.len(),
            },
        });
    }

    Ok(FieldMacroblockPrediction {
        top: checked_field_prediction_for_parity(layout, address, FieldParity::Top, prediction.top)
            .map_err(|error| FramePredictionReconstructionError {
                direction: Some(direction),
                error,
            })?,
        bottom: checked_field_prediction_for_parity(
            layout,
            address,
            FieldParity::Bottom,
            prediction.bottom,
        )
        .map_err(|error| FramePredictionReconstructionError {
            direction: Some(direction),
            error,
        })?,
    })
}

fn checked_field_prediction_for_parity(
    layout: FrameLayout,
    address: usize,
    destination_field: FieldParity,
    motion: FieldMotion,
) -> Result<MacroblockPrediction, InterMacroblockReconstructionError> {
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let row = address / macroblock_width;
    let column = address % macroblock_width;
    let luma_stride = 2 * layout.y_stride;
    let luma = checked_strided_prediction(
        0,
        column * 16,
        row * 8,
        16,
        8,
        usize::from(layout.coded_width),
        usize::from(layout.coded_height) / 2,
        luma_stride,
        field_plane_offset(0, layout.y_stride, destination_field),
        field_plane_offset(0, layout.y_stride, motion.source),
        motion.vector,
    )?;

    let chroma_vector = MotionVector {
        horizontal: motion.vector.horizontal / 2,
        vertical: motion.vector.vertical / 2,
    };
    let chroma_width = usize::from(layout.coded_width) / 2;
    let chroma_field_height = usize::from(layout.coded_height) / 4;
    let chroma_stride = 2 * layout.chroma_stride;
    let cb = checked_strided_prediction(
        1,
        column * 8,
        row * 4,
        8,
        4,
        chroma_width,
        chroma_field_height,
        chroma_stride,
        field_plane_offset(layout.cb_offset, layout.chroma_stride, destination_field),
        field_plane_offset(layout.cb_offset, layout.chroma_stride, motion.source),
        chroma_vector,
    )?;
    let cr = checked_strided_prediction(
        2,
        column * 8,
        row * 4,
        8,
        4,
        chroma_width,
        chroma_field_height,
        chroma_stride,
        field_plane_offset(layout.cr_offset, layout.chroma_stride, destination_field),
        field_plane_offset(layout.cr_offset, layout.chroma_stride, motion.source),
        chroma_vector,
    )?;
    Ok(MacroblockPrediction { luma, cb, cr })
}

const fn field_plane_offset(base: usize, stride: usize, parity: FieldParity) -> usize {
    match parity {
        FieldParity::Top => base,
        FieldParity::Bottom => base + stride,
    }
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
    checked_strided_prediction(
        plane,
        destination_x,
        destination_y,
        width,
        height,
        plane_width,
        plane_height,
        stride,
        plane_offset,
        plane_offset,
        vector,
    )
}

#[allow(clippy::too_many_arguments)]
fn checked_strided_prediction(
    plane: u8,
    destination_x: usize,
    destination_y: usize,
    width: usize,
    height: usize,
    plane_width: usize,
    plane_height: usize,
    stride: usize,
    destination_offset: usize,
    source_offset: usize,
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
        destination_origin: destination_offset + destination_y * stride + destination_x,
        source_origin: source_offset + source_y * stride + source_x,
        stride,
        width,
        height,
        half_horizontal,
        half_vertical,
    })
}

fn predict_halfpel_block(destination: &mut [u8], reference: &[u8], block: PredictionBlock) {
    for row in 0..block.height {
        let destination_start = block.destination_origin + row * block.stride;
        let destination_row = &mut destination[destination_start..destination_start + block.width];
        let source_start = block.source_origin + row * block.stride;
        let source_row = &reference[source_start..source_start + block.width];
        match (block.half_horizontal, block.half_vertical) {
            (false, false) => destination_row.copy_from_slice(source_row),
            (true, false) => {
                let source_next = &reference[source_start + 1..=source_start + block.width];
                for ((destination, &left), &right) in destination_row
                    .iter_mut()
                    .zip(source_row.iter())
                    .zip(source_next.iter())
                {
                    *destination = u8::try_from((u16::from(left) + u16::from(right) + 1) >> 1)
                        .unwrap_or(u8::MAX);
                }
            }
            (false, true) => {
                let source_below = &reference
                    [source_start + block.stride..source_start + block.stride + block.width];
                for ((destination, &top), &bottom) in destination_row
                    .iter_mut()
                    .zip(source_row.iter())
                    .zip(source_below.iter())
                {
                    *destination = u8::try_from((u16::from(top) + u16::from(bottom) + 1) >> 1)
                        .unwrap_or(u8::MAX);
                }
            }
            (true, true) => {
                let source_right = &reference[source_start + 1..=source_start + block.width];
                let source_below = &reference
                    [source_start + block.stride..source_start + block.stride + block.width];
                let source_below_right = &reference
                    [source_start + block.stride + 1..=source_start + block.stride + block.width];
                for ((((destination, &top_left), &top_right), &bottom_left), &bottom_right) in
                    destination_row
                        .iter_mut()
                        .zip(source_row.iter())
                        .zip(source_right.iter())
                        .zip(source_below.iter())
                        .zip(source_below_right.iter())
                {
                    *destination = u8::try_from(
                        (u16::from(top_left)
                            + u16::from(top_right)
                            + u16::from(bottom_left)
                            + u16::from(bottom_right)
                            + 2)
                            >> 2,
                    )
                    .unwrap_or(u8::MAX);
                }
            }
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

#[cfg(test)]
fn predict_halfpel_block_reference(
    destination: &mut [u8],
    reference: &[u8],
    block: PredictionBlock,
) {
    for row in 0..block.height {
        for column in 0..block.width {
            let sample = prediction_sample(reference, block, row, column);
            destination[block.destination_origin + row * block.stride + column] =
                u8::try_from(sample).unwrap_or(u8::MAX);
        }
    }
}

fn predict_macroblock_with_kernel<Kernel: MotionCompensationKernel>(
    destination: &mut [u8],
    reference: &[u8],
    prediction: MacroblockPrediction,
    kernel: &mut Kernel,
) {
    kernel.predict_macroblock(
        destination,
        reference,
        [prediction.luma, prediction.cb, prediction.cr],
    );
}

fn predict_field_macroblock<Kernel: MotionCompensationKernel>(
    destination: &mut [u8],
    reference: &[u8],
    prediction: &FieldMacroblockPrediction,
    kernel: &mut Kernel,
) {
    predict_macroblock_with_kernel(destination, reference, prediction.top, kernel);
    predict_macroblock_with_kernel(destination, reference, prediction.bottom, kernel);
}

fn average_macroblock_with_kernel<Kernel: MotionCompensationKernel>(
    destination: &mut [u8],
    forward_reference: &[u8],
    forward: MacroblockPrediction,
    backward_reference: &[u8],
    backward: MacroblockPrediction,
    kernel: &mut Kernel,
) {
    let forward = [forward.luma, forward.cb, forward.cr];
    let backward = [backward.luma, backward.cb, backward.cr];
    for (forward_block, backward_block) in forward.iter().zip(backward.iter()) {
        debug_assert_eq!(
            forward_block.destination_origin,
            backward_block.destination_origin
        );
        debug_assert_eq!(forward_block.width, backward_block.width);
        debug_assert_eq!(forward_block.height, backward_block.height);
    }
    kernel.average_macroblock(
        destination,
        forward_reference,
        forward,
        backward_reference,
        backward,
    );
}

fn average_prediction_block(
    destination: &mut [u8],
    forward_reference: &[u8],
    forward: PredictionBlock,
    backward_reference: &[u8],
    backward: PredictionBlock,
) {
    let mut forward_row = [0_u16; 16];
    let mut backward_row = [0_u16; 16];
    for row in 0..forward.height {
        prediction_row(forward_reference, forward, row, &mut forward_row);
        prediction_row(backward_reference, backward, row, &mut backward_row);
        let destination_start = forward.destination_origin + row * forward.stride;
        let destination_row =
            &mut destination[destination_start..destination_start + forward.width];
        for ((destination, &forward_sample), &backward_sample) in destination_row
            .iter_mut()
            .zip(forward_row.iter())
            .zip(backward_row.iter())
        {
            *destination =
                u8::try_from((forward_sample + backward_sample + 1) >> 1).unwrap_or(u8::MAX);
        }
    }
}

#[cfg(test)]
fn average_prediction_block_reference(
    destination: &mut [u8],
    forward_reference: &[u8],
    forward: PredictionBlock,
    backward_reference: &[u8],
    backward: PredictionBlock,
) {
    for row in 0..forward.height {
        for column in 0..forward.width {
            let forward_sample = prediction_sample(forward_reference, forward, row, column);
            let backward_sample = prediction_sample(backward_reference, backward, row, column);
            let combined = (forward_sample + backward_sample + 1) >> 1;
            destination[forward.destination_origin + row * forward.stride + column] =
                u8::try_from(combined).unwrap_or(u8::MAX);
        }
    }
}

fn prediction_row(reference: &[u8], block: PredictionBlock, row: usize, output: &mut [u16; 16]) {
    let source_start = block.source_origin + row * block.stride;
    let source_row = &reference[source_start..source_start + block.width];
    match (block.half_horizontal, block.half_vertical) {
        (false, false) => {
            for (output, &sample) in output.iter_mut().zip(source_row.iter()) {
                *output = u16::from(sample);
            }
        }
        (true, false) => {
            let source_right = &reference[source_start + 1..=source_start + block.width];
            for ((output, &left), &right) in output
                .iter_mut()
                .zip(source_row.iter())
                .zip(source_right.iter())
            {
                *output = (u16::from(left) + u16::from(right) + 1) >> 1;
            }
        }
        (false, true) => {
            let source_below =
                &reference[source_start + block.stride..source_start + block.stride + block.width];
            for ((output, &top), &bottom) in output
                .iter_mut()
                .zip(source_row.iter())
                .zip(source_below.iter())
            {
                *output = (u16::from(top) + u16::from(bottom) + 1) >> 1;
            }
        }
        (true, true) => {
            let source_right = &reference[source_start + 1..=source_start + block.width];
            let source_below =
                &reference[source_start + block.stride..source_start + block.stride + block.width];
            let source_below_right = &reference
                [source_start + block.stride + 1..=source_start + block.stride + block.width];
            for ((((output, &top_left), &top_right), &bottom_left), &bottom_right) in output
                .iter_mut()
                .zip(source_row.iter())
                .zip(source_right.iter())
                .zip(source_below.iter())
                .zip(source_below_right.iter())
            {
                *output = (u16::from(top_left)
                    + u16::from(top_right)
                    + u16::from(bottom_left)
                    + u16::from(bottom_right)
                    + 2)
                    >> 2;
            }
        }
    }
}

fn average_field_macroblock<Kernel: MotionCompensationKernel>(
    destination: &mut [u8],
    forward_reference: &[u8],
    forward: &FieldMacroblockPrediction,
    backward_reference: &[u8],
    backward: &FieldMacroblockPrediction,
    kernel: &mut Kernel,
) {
    average_macroblock_with_kernel(
        destination,
        forward_reference,
        forward.top,
        backward_reference,
        backward.top,
        kernel,
    );
    average_macroblock_with_kernel(
        destination,
        forward_reference,
        forward.bottom,
        backward_reference,
        backward.bottom,
        kernel,
    );
}

fn add_residual_blocks<Kernel: MotionCompensationKernel>(
    layout: FrameLayout,
    frame: &mut [u8],
    address: usize,
    residuals: &[SpatialBlock; BLOCKS_PER_MACROBLOCK],
    dct_type: LumaDctType,
    coded_block_pattern: Option<u8>,
    kernel: &mut Kernel,
) {
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let row = address / macroblock_width;
    let column = address % macroblock_width;
    let luma_origin = row * 16 * layout.y_stride + column * 16;
    for (block_index, block) in residuals[..4].iter().enumerate() {
        if coded_block_pattern.is_some_and(|pattern| pattern & (1 << (5 - block_index)) == 0) {
            continue;
        }
        let block_column = block_index % 2;
        let (origin, stride) = match dct_type {
            LumaDctType::Frame => (
                luma_origin + (block_index / 2) * 8 * layout.y_stride + block_column * 8,
                layout.y_stride,
            ),
            LumaDctType::Field => (
                luma_origin + (block_index / 2) * layout.y_stride + block_column * 8,
                2 * layout.y_stride,
            ),
        };
        add_known_residual_block(
            frame,
            origin,
            stride,
            block,
            coded_block_pattern.is_some(),
            kernel,
        );
    }
    let chroma_origin = row * 8 * layout.chroma_stride + column * 8;
    if coded_block_pattern.is_none_or(|pattern| pattern & 0b10 != 0) {
        add_known_residual_block(
            frame,
            layout.cb_offset + chroma_origin,
            layout.chroma_stride,
            &residuals[4],
            coded_block_pattern.is_some(),
            kernel,
        );
    }
    if coded_block_pattern.is_none_or(|pattern| pattern & 0b01 != 0) {
        add_known_residual_block(
            frame,
            layout.cr_offset + chroma_origin,
            layout.chroma_stride,
            &residuals[5],
            coded_block_pattern.is_some(),
            kernel,
        );
    }
}

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
fn add_coded_residual_blocks<Kernel: MotionCompensationKernel>(
    layout: FrameLayout,
    frame: &mut [u8],
    address: usize,
    residuals: &CodedResiduals,
    dct_type: LumaDctType,
    kernel: &mut Kernel,
) {
    let macroblock_width = usize::from(layout.coded_width) / 16;
    let row = address / macroblock_width;
    let column = address % macroblock_width;
    let luma_origin = row * 16 * layout.y_stride + column * 16;
    let chroma_origin = row * 8 * layout.chroma_stride + column * 8;
    for position in 0..residuals.len() {
        let (index, block) = residuals.get(position);
        let (origin, stride) = match index {
            0..=3 => {
                let block_column = index % 2;
                match dct_type {
                    LumaDctType::Frame => (
                        luma_origin + (index / 2) * 8 * layout.y_stride + block_column * 8,
                        layout.y_stride,
                    ),
                    LumaDctType::Field => (
                        luma_origin + (index / 2) * layout.y_stride + block_column * 8,
                        2 * layout.y_stride,
                    ),
                }
            }
            4 => (layout.cb_offset + chroma_origin, layout.chroma_stride),
            5 => (layout.cr_offset + chroma_origin, layout.chroma_stride),
            _ => unreachable!("coded residual index is below six"),
        };
        kernel.add_residual_block(frame, origin, stride, block);
    }
}

fn add_known_residual_block<Kernel: MotionCompensationKernel>(
    frame: &mut [u8],
    origin: usize,
    stride: usize,
    block: &SpatialBlock,
    known_coded: bool,
    kernel: &mut Kernel,
) {
    if known_coded || block.samples.iter().any(|&residual| residual != 0) {
        kernel.add_residual_block(frame, origin, stride, block);
    }
}

fn add_residual_block_samples(
    frame: &mut [u8],
    origin: usize,
    stride: usize,
    block: &SpatialBlock,
) {
    for (row, samples) in block.samples.as_chunks::<8>().0.iter().enumerate() {
        let destination_start = origin + row * stride;
        let destination_row = &mut frame[destination_start..destination_start + 8];
        for (destination, &residual) in destination_row.iter_mut().zip(samples.iter()) {
            let reconstructed = i16::from(*destination) + residual;
            *destination = if reconstructed < 0 {
                0
            } else if reconstructed > 255 {
                255
            } else {
                u8::try_from(reconstructed).expect("a clamped sample fits u8")
            };
        }
    }
}

#[cfg(test)]
fn add_residual_block_reference(
    frame: &mut [u8],
    origin: usize,
    stride: usize,
    block: &SpatialBlock,
) {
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

#[cfg(test)]
mod motion_tests {
    use alloc::{vec, vec::Vec};

    use super::{
        FieldBasedFramePrediction, FieldMotion, FieldPrediction, FramePrediction,
        FramePredictionReconstructionError, InterMacroblockReconstructionError, PredictionBlock,
        add_known_residual_block, add_residual_block_reference, average_prediction_block,
        average_prediction_block_reference, predict_halfpel_block, predict_halfpel_block_reference,
        reconstruct_field_predicted_frame_macroblock, reconstruct_frame_predicted_macroblock,
        reconstruct_inter_macroblock,
    };
    use crate::{
        AspectRatio, DecodeLimits, FieldParity, FrameLayout, FrameRate, IntraQuantizerMatrix,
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
                progressive_sequence: true,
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

    fn kernel_reference(seed: u8) -> Vec<u8> {
        (0_u16..1024)
            .map(|index| {
                let mixed =
                    index.wrapping_mul(73).wrapping_add(u16::from(seed) * 151) ^ (index >> 3);
                mixed.to_le_bytes()[0]
            })
            .collect()
    }

    fn prediction_block(
        source_origin: usize,
        width: usize,
        height: usize,
        half_horizontal: bool,
        half_vertical: bool,
    ) -> PredictionBlock {
        PredictionBlock {
            destination_origin: 3,
            source_origin,
            stride: 32,
            width,
            height,
            half_horizontal,
            half_vertical,
        }
    }

    #[test]
    fn phase_specialized_prediction_matches_scalar_reference() {
        let reference = kernel_reference(7);
        for width in [8, 16] {
            for height in [8, 16] {
                for half_horizontal in [false, true] {
                    for half_vertical in [false, true] {
                        let block =
                            prediction_block(33, width, height, half_horizontal, half_vertical);
                        let mut expected = vec![0x5a; 1024];
                        let mut actual = expected.clone();
                        predict_halfpel_block_reference(&mut expected, &reference, block);
                        predict_halfpel_block(&mut actual, &reference, block);
                        assert_eq!(actual, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn phase_specialized_average_matches_scalar_reference() {
        let forward_reference = kernel_reference(11);
        let backward_reference = kernel_reference(19);
        for width in [8, 16] {
            for forward_horizontal in [false, true] {
                for forward_vertical in [false, true] {
                    for backward_horizontal in [false, true] {
                        for backward_vertical in [false, true] {
                            let forward = prediction_block(
                                33,
                                width,
                                8,
                                forward_horizontal,
                                forward_vertical,
                            );
                            let backward = prediction_block(
                                65,
                                width,
                                8,
                                backward_horizontal,
                                backward_vertical,
                            );
                            let mut expected = vec![0xa5; 1024];
                            let mut actual = expected.clone();
                            average_prediction_block_reference(
                                &mut expected,
                                &forward_reference,
                                forward,
                                &backward_reference,
                                backward,
                            );
                            average_prediction_block(
                                &mut actual,
                                &forward_reference,
                                forward,
                                &backward_reference,
                                backward,
                            );
                            assert_eq!(actual, expected);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn row_sliced_residual_add_matches_scalar_reference() {
        let mut state = 0x8f3d_9a71_62c5_440b_u64;
        for _ in 0..256 {
            let mut block = SpatialBlock { samples: [0; 64] };
            for residual in &mut block.samples {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                *residual = i16::from(state.to_le_bytes()[4]) * 2 - 256;
            }
            let frame = kernel_reference(state.to_le_bytes()[0]);
            let mut expected = frame.clone();
            let mut actual = frame;
            add_residual_block_reference(&mut expected, 5, 32, &block);
            add_known_residual_block(
                &mut actual,
                5,
                32,
                &block,
                false,
                &mut super::ScalarMotionCompensation,
            );
            assert_eq!(actual, expected);
        }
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

    #[test]
    fn frame_dual_prime_averages_same_and_opposite_reference_fields() {
        let layout = layout();
        let mut reference = vec![0_u8; layout.allocation_len()];
        for y in 0..usize::from(layout.coded_height) {
            let value = if y.is_multiple_of(2) { 10 } else { 30 };
            reference[y * layout.y_stride..y * layout.y_stride + usize::from(layout.coded_width)]
                .fill(value);
        }
        for plane_offset in [layout.cb_offset, layout.cr_offset] {
            for y in 0..usize::from(layout.coded_height) / 2 {
                let value = if y.is_multiple_of(2) { 10 } else { 30 };
                reference[plane_offset + y * layout.chroma_stride
                    ..plane_offset
                        + y * layout.chroma_stride
                        + usize::from(layout.coded_width) / 2]
                    .fill(value);
            }
        }
        let residuals = [SpatialBlock { samples: [0; 64] }; 6];
        let mut frame = vec![0; layout.allocation_len()];

        reconstruct_field_predicted_frame_macroblock(
            layout,
            &mut frame,
            FieldBasedFramePrediction::DualPrime {
                same: FieldPrediction {
                    reference: &reference,
                    top: FieldMotion {
                        source: FieldParity::Top,
                        vector: MotionVector::default(),
                    },
                    bottom: FieldMotion {
                        source: FieldParity::Bottom,
                        vector: MotionVector::default(),
                    },
                },
                opposite: FieldPrediction {
                    reference: &reference,
                    top: FieldMotion {
                        source: FieldParity::Bottom,
                        vector: MotionVector::default(),
                    },
                    bottom: FieldMotion {
                        source: FieldParity::Top,
                        vector: MotionVector::default(),
                    },
                },
            },
            0,
            &residuals,
            super::LumaDctType::Frame,
        )
        .expect("all four field predictions fit");

        for y in 0..16 {
            assert_eq!(
                &frame[y * layout.y_stride..y * layout.y_stride + 16],
                &[20; 16]
            );
        }
        for plane_offset in [layout.cb_offset, layout.cr_offset] {
            for y in 0..8 {
                assert_eq!(
                    &frame[plane_offset + y * layout.chroma_stride
                        ..plane_offset + y * layout.chroma_stride + 8],
                    &[20; 8]
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "reconstruction_tests.rs"]
mod field_tests;
