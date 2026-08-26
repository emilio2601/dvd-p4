//! Progressive intra-slice decoding from ITU-T H.262 (02/2000), clauses
//! 5.2.2 through 5.2.3, 6.2.4 through 6.2.6, 6.3.16 through 6.3.18,
//! and 7.1 through 7.6, including both Table 7-6 scale mappings.

use crate::{
    BitReader, DecodeError, FrameLayout, IntraCodingOptions, IntraDcComponent,
    IntraMacroblockReconstructionError, IntraQuantizerMatrix, InverseQuantizationError,
    QuantizerScaleType, SliceHeader, SpatialBlock, StartCodeUnit,
    dc::intra_dc_predictor_reset_value,
    decode_intra_block_with_options, inverse_dct,
    inverse_quantize_intra_block_with_precision_and_quantization,
    macroblock::{parse_intra_slice_start_with_dimensions, parse_next_intra_macroblock},
    motion::{FrameMotionFCode, PmvState, consume_concealment_motion_vector},
    reconstruct_intra_macroblock,
    reconstruction::validate_frame_len,
    sequence::{read_bits, require_zero_tail},
};

const BLOCK_COMPONENTS: [IntraDcComponent; 6] = [
    IntraDcComponent::Luma,
    IntraDcComponent::Luma,
    IntraDcComponent::Luma,
    IntraDcComponent::Luma,
    IntraDcComponent::Cb,
    IntraDcComponent::Cr,
];
const SLICE_END_LOOKAHEAD_BITS: usize = 23;

/// Failure while decoding or reconstructing a complete intra slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntraSliceDecodeError {
    /// Invalid or incomplete MPEG-2 syntax.
    Syntax(DecodeError),
    /// An invalid quantizer scale reached inverse quantization.
    InverseQuantization(InverseQuantizationError),
    /// Caller-owned frame storage cannot receive a decoded macroblock.
    Reconstruction(IntraMacroblockReconstructionError),
}

impl From<DecodeError> for IntraSliceDecodeError {
    fn from(error: DecodeError) -> Self {
        Self::Syntax(error)
    }
}

impl From<InverseQuantizationError> for IntraSliceDecodeError {
    fn from(error: InverseQuantizationError) -> Self {
        Self::InverseQuantization(error)
    }
}

impl From<IntraMacroblockReconstructionError> for IntraSliceDecodeError {
    fn from(error: IntraMacroblockReconstructionError) -> Self {
        Self::Reconstruction(error)
    }
}

/// Summary of one decoded intra slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedIntraSlice {
    /// Absolute address of the first macroblock in the slice.
    pub first_macroblock_address: u16,
    /// Absolute address of the final macroblock in the slice.
    pub last_macroblock_address: u16,
    /// Number of macroblocks decoded from the slice.
    pub macroblock_count: u16,
    /// Effective quantizer scale code after the final macroblock.
    pub quantizer_scale_code: u8,
    /// Payload-relative bit position immediately after the final block EOB.
    pub next_bit_offset: usize,
}

/// Decodes and reconstructs one supported progressive intra slice.
///
/// The function follows the slice's macroblocks in address order, carrying the
/// effective quantizer scale and the Y, Cb, and Cr DC predictors. Each of the
/// six 4:2:0 blocks is variable-length decoded, inverse-quantized, transformed,
/// and then placed into caller-owned frame storage. Address increments greater
/// than one after the first macroblock are rejected because the accepted
/// non-scalable I-picture subset cannot contain skipped macroblocks.
///
/// Frame length is validated before syntax decoding. A macroblock is not placed
/// until all six blocks have decoded successfully. If a later macroblock fails,
/// earlier complete macroblocks remain reconstructed in `frame` while the
/// failing macroblock remains unchanged.
///
/// # Errors
///
/// Returns [`IntraSliceDecodeError`] for malformed or incomplete slice syntax,
/// an invalid quantizer scale, or caller storage that cannot hold the frame.
pub fn decode_intra_slice(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    layout: FrameLayout,
    frame: &mut [u8],
) -> Result<DecodedIntraSlice, IntraSliceDecodeError> {
    decode_intra_slice_with_matrix(unit, slice, layout, &IntraQuantizerMatrix::DEFAULT, frame)
}

/// Decodes and reconstructs one supported progressive intra slice using the
/// validated sequence intra matrix.
///
/// This is the matrix-aware scalar reference path used by the streaming
/// decoder. It has the same bounded storage and all-or-nothing macroblock write
/// boundary as [`decode_intra_slice`].
///
/// # Errors
///
/// Returns [`IntraSliceDecodeError`] for malformed or incomplete slice syntax,
/// an invalid quantizer scale, or caller storage that cannot hold the frame.
pub fn decode_intra_slice_with_matrix(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    layout: FrameLayout,
    intra_quantizer_matrix: &IntraQuantizerMatrix,
    frame: &mut [u8],
) -> Result<DecodedIntraSlice, IntraSliceDecodeError> {
    decode_intra_slice_with_quantization(
        unit,
        slice,
        layout,
        intra_quantizer_matrix,
        QuantizerScaleType::Linear,
        frame,
    )
}

/// Decodes and reconstructs one supported progressive intra slice using all
/// validated inverse-quantization controls.
///
/// # Errors
///
/// Returns [`IntraSliceDecodeError`] for malformed or incomplete slice syntax,
/// an invalid quantizer scale, or caller storage that cannot hold the frame.
pub fn decode_intra_slice_with_quantization(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    layout: FrameLayout,
    intra_quantizer_matrix: &IntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    frame: &mut [u8],
) -> Result<DecodedIntraSlice, IntraSliceDecodeError> {
    decode_intra_slice_with_options(
        unit,
        slice,
        layout,
        intra_quantizer_matrix,
        quantizer_scale_type,
        IntraCodingOptions::DEFAULT,
        frame,
    )
}

/// Decodes and reconstructs one progressive intra slice using all validated
/// picture-level coefficient coding and inverse-quantization controls.
///
/// This scalar function is the portable correctness boundary for alternate
/// coefficient VLCs, inverse scans, and intra DC precisions. The compatibility
/// entry points above delegate here with [`IntraCodingOptions::DEFAULT`].
///
/// # Errors
///
/// Returns [`IntraSliceDecodeError`] for malformed or incomplete slice syntax,
/// an invalid quantizer scale, or caller storage that cannot hold the frame.
pub fn decode_intra_slice_with_options(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    layout: FrameLayout,
    intra_quantizer_matrix: &IntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    options: IntraCodingOptions,
    frame: &mut [u8],
) -> Result<DecodedIntraSlice, IntraSliceDecodeError> {
    decode_intra_slice_with_picture_options(
        unit,
        slice,
        layout,
        intra_quantizer_matrix,
        quantizer_scale_type,
        options,
        None,
        frame,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_intra_slice_with_picture_options(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    layout: FrameLayout,
    intra_quantizer_matrix: &IntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    options: IntraCodingOptions,
    concealment_f_code: Option<FrameMotionFCode>,
    frame: &mut [u8],
) -> Result<DecodedIntraSlice, IntraSliceDecodeError> {
    validate_frame_len(layout, frame.len())?;

    let macroblock_width = layout.coded_width / 16;
    let macroblock_height = layout.coded_height / 16;
    let start =
        parse_intra_slice_start_with_dimensions(unit, slice, macroblock_width, macroblock_height)?;
    let first_macroblock_address = start.macroblock.address;
    let mut header = start.macroblock;
    let mut predictors = [intra_dc_predictor_reset_value(options.dc_precision); 3];
    let mut pmv = PmvState::default();
    let mut macroblock_count = 0_u16;

    loop {
        let mut spatial_blocks = [SpatialBlock { samples: [0; 64] }; 6];
        let mut bit_offset = header.block_bit_offset;
        if let Some(f_code) = concealment_f_code {
            bit_offset = consume_concealment_motion_vector(unit, bit_offset, f_code, &mut pmv)?;
        }
        for (component, spatial) in BLOCK_COMPONENTS.iter().zip(spatial_blocks.iter_mut()) {
            let block = decode_intra_block_with_options(
                unit,
                bit_offset,
                *component,
                &mut predictors,
                options,
            )?;
            bit_offset = block.next_bit_offset;
            let coefficients = inverse_quantize_intra_block_with_precision_and_quantization(
                &block,
                header.quantizer_scale_code,
                intra_quantizer_matrix,
                quantizer_scale_type,
                options.dc_precision,
            )?;
            *spatial = inverse_dct(&coefficients);
        }

        reconstruct_intra_macroblock(layout, frame, header.address, &spatial_blocks)?;
        macroblock_count += 1;

        if slice_ends_after(unit, bit_offset)? {
            return Ok(DecodedIntraSlice {
                first_macroblock_address,
                last_macroblock_address: header.address,
                macroblock_count,
                quantizer_scale_code: header.quantizer_scale_code,
                next_bit_offset: bit_offset,
            });
        }

        header = parse_next_intra_macroblock(
            unit,
            bit_offset,
            header.address,
            header.quantizer_scale_code,
            start.macroblock_width,
            start.macroblock_row,
        )?;
    }
}

pub(crate) fn slice_ends_after(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
) -> Result<bool, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;
    let lookahead_bits = reader.remaining().min(SLICE_END_LOOKAHEAD_BITS);
    let lookahead = read_bits(
        &mut reader,
        u8::try_from(lookahead_bits).unwrap_or_default(),
        base_offset,
        crate::SyntaxContext::Macroblock,
    )?;
    if lookahead != 0 {
        return Ok(false);
    }

    let mut padding = BitReader::new(unit.payload);
    skip_to_offset(&mut padding, bit_offset, base_offset)?;
    require_zero_tail(&mut padding, base_offset, crate::SyntaxContext::Macroblock)?;
    Ok(true)
}

fn skip_to_offset(
    reader: &mut BitReader<'_>,
    mut bit_count: usize,
    base_offset: u64,
) -> Result<(), DecodeError> {
    while bit_count != 0 {
        let chunk = u8::try_from(bit_count.min(32)).unwrap_or(32);
        read_bits(reader, chunk, base_offset, crate::SyntaxContext::Macroblock)?;
        bit_count -= usize::from(chunk);
    }
    Ok(())
}
