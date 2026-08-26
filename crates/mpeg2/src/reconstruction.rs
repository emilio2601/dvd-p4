//! Progressive 4:2:0 intra-macroblock reconstruction from ITU-T H.262
//! (02/2000), clauses 6.1.3 and 6.3.17, Figure 6-10, and clauses 7.6
//! and 7.6.8.

use crate::{FrameLayout, SpatialBlock};

const BLOCK_WIDTH: usize = 8;
const LUMA_BLOCKS: usize = 4;
const BLOCKS_PER_MACROBLOCK: usize = 6;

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

pub(crate) fn validate_frame_len(
    layout: FrameLayout,
    frame_len: usize,
) -> Result<(), IntraMacroblockReconstructionError> {
    if frame_len < layout.allocation_len() {
        return Err(IntraMacroblockReconstructionError::FrameTooShort {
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
