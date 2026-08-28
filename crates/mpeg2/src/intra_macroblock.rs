//! Shared intra-macroblock decoding used by I- and P-picture slice state machines.

use crate::{
    DecodeError, FrameLayout, IntraDcComponent, IntraMacroblockReconstructionError,
    IntraQuantizationSettings, IntraQuantizerMatrix, InverseQuantizationError,
    PictureBlockCodingOptions, PictureStructure, QuantizerScaleType, SpatialBlock, StartCodeUnit,
    decode_intra_block_with_options, inverse_dct, inverse_quantize_intra_block,
    reconstruction::{
        LumaDctType, reconstruct_intra_field_macroblock, reconstruct_intra_macroblock_with_dct_type,
    },
};

const BLOCK_COMPONENTS: [IntraDcComponent; 6] = [
    IntraDcComponent::Luma,
    IntraDcComponent::Luma,
    IntraDcComponent::Luma,
    IntraDcComponent::Luma,
    IntraDcComponent::Cb,
    IntraDcComponent::Cr,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IntraMacroblockDecodeError {
    Syntax(DecodeError),
    InverseQuantization(InverseQuantizationError),
    Reconstruction(IntraMacroblockReconstructionError),
}

impl From<DecodeError> for IntraMacroblockDecodeError {
    fn from(error: DecodeError) -> Self {
        Self::Syntax(error)
    }
}

impl From<InverseQuantizationError> for IntraMacroblockDecodeError {
    fn from(error: InverseQuantizationError) -> Self {
        Self::InverseQuantization(error)
    }
}

impl From<IntraMacroblockReconstructionError> for IntraMacroblockDecodeError {
    fn from(error: IntraMacroblockReconstructionError) -> Self {
        Self::Reconstruction(error)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct IntraMacroblockContext<'a> {
    pub layout: FrameLayout,
    pub matrix: &'a IntraQuantizerMatrix,
    pub quantizer_scale_code: u8,
    pub scale_type: QuantizerScaleType,
    pub options: PictureBlockCodingOptions,
    pub picture_structure: PictureStructure,
}

/// Decodes all six blocks before reconstructing one intra macroblock.
///
/// The caller owns slice-specific predictor reset, concealment-vector, address,
/// and completion policy. No destination sample is changed unless every block
/// decodes, inverse-quantizes, and transforms successfully.
/// Decodes all six intra blocks transactionally and places luma samples using
/// the frame picture's selected DCT organisation.
pub(crate) fn decode_and_reconstruct_intra_macroblock_with_dct_type(
    context: IntraMacroblockContext<'_>,
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    address: u16,
    dc_predictors: &mut [i16; 3],
    frame: &mut [u8],
    dct_type: LumaDctType,
) -> Result<usize, IntraMacroblockDecodeError> {
    let mut blocks = [SpatialBlock { samples: [0; 64] }; 6];
    let mut next_bit_offset = bit_offset;
    for (component, spatial) in BLOCK_COMPONENTS.iter().zip(blocks.iter_mut()) {
        let block = decode_intra_block_with_options(
            unit,
            next_bit_offset,
            *component,
            dc_predictors,
            context.options,
        )?;
        next_bit_offset = block.next_bit_offset;
        let coefficients = inverse_quantize_intra_block(
            &block,
            context.quantizer_scale_code,
            IntraQuantizationSettings {
                matrix: context.matrix,
                scale_type: context.scale_type,
                dc_precision: context.options.dc_precision,
            },
        )?;
        *spatial = inverse_dct(&coefficients);
    }
    match context.picture_structure {
        PictureStructure::Frame => reconstruct_intra_macroblock_with_dct_type(
            context.layout,
            frame,
            address,
            &blocks,
            dct_type,
        )?,
        PictureStructure::TopField | PictureStructure::BottomField => {
            reconstruct_intra_field_macroblock(
                context.layout,
                frame,
                address,
                &blocks,
                context
                    .picture_structure
                    .field_parity()
                    .expect("field picture has a parity"),
            )?;
        }
    }
    Ok(next_bit_offset)
}
