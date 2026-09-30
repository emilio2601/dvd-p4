//! Shared intra-macroblock decoding used by I- and P-picture slice state machines.

#[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
use crate::IntraQuantizationSettings;
#[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
use crate::block::decode_intra_block_with_options_from_reader_profiled;
#[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
use crate::block::decode_quantized_intra_block_from_reader_profiled;
use crate::{
    BitReader, DecodeError, FrameLayout, IntraDcComponent, IntraMacroblockReconstructionError,
    IntraQuantizerMatrix, InverseDctKernel, InverseQuantizationError, InverseQuantizationKernel,
    PictureBlockCodingOptions, PictureStructure, QuantizerScaleType, ScalarInverseDct,
    ScalarInverseQuantization, SpatialBlock, StartCodeUnit,
    predicted_slice::reader_at,
    profile::{DecodeProfileStage, DecodeProfiler, NoopDecodeProfiler},
    reconstruction::{
        LumaDctType, reconstruct_intra_field_macroblock_with_kernel,
        reconstruct_intra_macroblock_with_kernel,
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
    decode_and_reconstruct_intra_macroblock_profiled(
        context,
        unit,
        bit_offset,
        address,
        dc_predictors,
        frame,
        dct_type,
        &mut NoopDecodeProfiler,
        &mut ScalarInverseQuantization,
        &mut ScalarInverseDct,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_and_reconstruct_intra_macroblock_profiled<
    Profiler: DecodeProfiler,
    Quantizer: InverseQuantizationKernel,
    Idct: InverseDctKernel,
>(
    context: IntraMacroblockContext<'_>,
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    address: u16,
    dc_predictors: &mut [i16; 3],
    frame: &mut [u8],
    dct_type: LumaDctType,
    profiler: &mut Profiler,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
) -> Result<usize, IntraMacroblockDecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = reader_at(unit, bit_offset)?;
    decode_and_reconstruct_intra_macroblock_from_reader_profiled(
        context,
        &mut reader,
        base_offset,
        address,
        dc_predictors,
        frame,
        dct_type,
        profiler,
        quantizer,
        idct,
    )?;
    Ok(reader.position())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
pub(crate) fn decode_and_reconstruct_intra_macroblock_from_reader_profiled<
    Profiler: DecodeProfiler,
    Quantizer: InverseQuantizationKernel,
    Idct: InverseDctKernel,
>(
    context: IntraMacroblockContext<'_>,
    reader: &mut BitReader<'_>,
    base_offset: u64,
    address: u16,
    dc_predictors: &mut [i16; 3],
    frame: &mut [u8],
    dct_type: LumaDctType,
    profiler: &mut Profiler,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
) -> Result<(), IntraMacroblockDecodeError> {
    #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
    let quantizer_scale = context.scale_type.resolve(context.quantizer_scale_code)?;
    #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
    let _ = quantizer;
    let mut blocks = [SpatialBlock { samples: [0; 64] }; 6];
    for (component, spatial) in BLOCK_COMPONENTS.iter().zip(blocks.iter_mut()) {
        profiler.begin(DecodeProfileStage::IntraCoefficientDecode);
        #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
        let block = decode_intra_block_with_options_from_reader_profiled(
            reader,
            base_offset,
            *component,
            dc_predictors,
            context.options,
            profiler,
        );
        #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
        let block = decode_quantized_intra_block_from_reader_profiled(
            reader,
            base_offset,
            *component,
            dc_predictors,
            context.options,
            quantizer_scale,
            context.matrix.raster_order(),
            profiler,
        );
        profiler.end(DecodeProfileStage::IntraCoefficientDecode);
        let block = block?;
        profiler.intra_block_density(block.non_zero_count);
        #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
        let dc_only = block.non_zero_count == u8::from(block.coefficients[0] != 0);
        #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
        let dc_only = block.non_zero_count == u8::from(block.coefficients.coefficients[0] != 0);
        #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
        let transformed = {
            profiler.begin(DecodeProfileStage::InverseQuantization);
            let settings = IntraQuantizationSettings {
                matrix: context.matrix,
                scale_type: context.scale_type,
                dc_precision: context.options.dc_precision,
            };
            let coefficients = if dc_only {
                quantizer.inverse_quantize_intra_dc_only(
                    &block,
                    context.quantizer_scale_code,
                    settings,
                )
            } else {
                quantizer.inverse_quantize_intra(&block, context.quantizer_scale_code, settings)
            };
            profiler.end(DecodeProfileStage::InverseQuantization);
            let coefficients = coefficients?;
            profiler.begin(DecodeProfileStage::InverseDct);
            let transformed = if dc_only {
                idct.transform_intra_dc_only(&coefficients)
            } else {
                idct.transform_intra(&coefficients)
            };
            profiler.end(DecodeProfileStage::InverseDct);
            transformed
        };
        #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
        let transformed = {
            profiler.begin(DecodeProfileStage::InverseQuantization);
            profiler.end(DecodeProfileStage::InverseQuantization);
            profiler.begin(DecodeProfileStage::InverseDct);
            let transformed = if dc_only {
                idct.transform_intra_dc_only(&block.coefficients)
            } else {
                idct.transform_intra(&block.coefficients)
            };
            profiler.end(DecodeProfileStage::InverseDct);
            transformed
        };
        *spatial = transformed;
    }
    profiler.begin(DecodeProfileStage::IntraSamplePlacement);
    let reconstruction = match context.picture_structure {
        PictureStructure::Frame => reconstruct_intra_macroblock_with_kernel(
            context.layout,
            frame,
            address,
            &blocks,
            dct_type,
            idct,
        ),
        PictureStructure::TopField | PictureStructure::BottomField => {
            reconstruct_intra_field_macroblock_with_kernel(
                context.layout,
                frame,
                address,
                &blocks,
                context
                    .picture_structure
                    .field_parity()
                    .expect("field picture has a parity"),
                idct,
            )
        }
    };
    profiler.end(DecodeProfileStage::IntraSamplePlacement);
    reconstruction?;
    Ok(())
}
