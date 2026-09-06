//! Progressive intra-slice decoding from ITU-T H.262 (02/2000), clauses
//! 5.2.2 through 5.2.3, 6.2.4 through 6.2.6, 6.3.16 through 6.3.18,
//! and 7.1 through 7.6, including both Table 7-6 scale mappings.

use crate::{
    DecodeError, DecodeProfiler, FrameLayout, FrameStorageError,
    IntraMacroblockReconstructionError, IntraQuantizerMatrix, InverseDctKernel,
    InverseQuantizationError, InverseQuantizationKernel, NoopDecodeProfiler,
    PictureBlockCodingOptions, QuantizerScaleType, ScalarInverseDct, ScalarInverseQuantization,
    SliceHeader, StartCodeUnit,
    dc::intra_dc_predictor_reset_value,
    intra_macroblock::{
        IntraMacroblockContext, IntraMacroblockDecodeError,
        decode_and_reconstruct_intra_macroblock_from_reader_profiled,
    },
    macroblock::{
        parse_intra_slice_start_with_dimensions, parse_next_intra_macroblock_from_reader,
    },
    motion::{
        FrameMotionFCode, PmvState, consume_concealment_motion_vector_from_reader,
        consume_field_concealment_motion_vector_from_reader,
    },
    predicted_slice::reader_at,
    reconstruction::validate_frame_len,
    slice_data::slice_ends_after_reader,
};

/// Failure while decoding or reconstructing a complete intra slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntraSliceDecodeError {
    /// Invalid or incomplete MPEG-2 syntax.
    Syntax(DecodeError),
    /// An invalid quantizer scale reached inverse quantization.
    InverseQuantization(InverseQuantizationError),
    /// Caller-owned storage cannot hold the validated frame layout.
    FrameStorage(FrameStorageError),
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

impl From<FrameStorageError> for IntraSliceDecodeError {
    fn from(error: FrameStorageError) -> Self {
        Self::FrameStorage(error)
    }
}

impl From<IntraMacroblockDecodeError> for IntraSliceDecodeError {
    fn from(error: IntraMacroblockDecodeError) -> Self {
        match error {
            IntraMacroblockDecodeError::Syntax(error) => Self::Syntax(error),
            IntraMacroblockDecodeError::InverseQuantization(error) => {
                Self::InverseQuantization(error)
            }
            IntraMacroblockDecodeError::Reconstruction(error) => Self::Reconstruction(error),
        }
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

/// Complete frame-picture context for scalar intra-slice decoding.
#[derive(Clone, Copy, Debug)]
pub struct IntraSliceContext<'a> {
    /// Validated coded and visible frame dimensions.
    pub layout: FrameLayout,
    /// Active sequence or picture intra quantizer matrix.
    pub intra_quantizer_matrix: &'a IntraQuantizerMatrix,
    /// Picture-signalled quantizer scale mapping.
    pub quantizer_scale_type: QuantizerScaleType,
    /// Picture-level coefficient coding controls.
    pub options: PictureBlockCodingOptions,
}

impl IntraSliceContext<'_> {
    /// Constructs the common default-picture context for `layout`.
    #[must_use]
    pub const fn new(layout: FrameLayout) -> Self {
        Self {
            layout,
            intra_quantizer_matrix: &IntraQuantizerMatrix::DEFAULT,
            quantizer_scale_type: QuantizerScaleType::Linear,
            options: PictureBlockCodingOptions::DEFAULT,
        }
    }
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
    context: IntraSliceContext<'_>,
    frame: &mut [u8],
) -> Result<DecodedIntraSlice, IntraSliceDecodeError> {
    validate_frame_len(context.layout, frame.len())?;
    let macroblock_width = context.layout.coded_width / 16;
    let macroblock_height = context.layout.coded_height / 16;
    let start =
        parse_intra_slice_start_with_dimensions(unit, slice, macroblock_width, macroblock_height)?;
    decode_prepared_intra_slice(
        unit,
        start,
        context.layout,
        context.intra_quantizer_matrix,
        context.quantizer_scale_type,
        context.options,
        false,
        crate::PictureStructure::Frame,
        None,
        frame,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_prepared_intra_slice(
    unit: StartCodeUnit<'_>,
    start: crate::IntraSliceStart,
    layout: FrameLayout,
    intra_quantizer_matrix: &IntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    options: PictureBlockCodingOptions,
    dct_type_present: bool,
    picture_structure: crate::PictureStructure,
    concealment_f_code: Option<FrameMotionFCode>,
    frame: &mut [u8],
) -> Result<DecodedIntraSlice, IntraSliceDecodeError> {
    decode_prepared_intra_slice_profiled(
        unit,
        start,
        layout,
        intra_quantizer_matrix,
        quantizer_scale_type,
        options,
        dct_type_present,
        picture_structure,
        concealment_f_code,
        frame,
        &mut NoopDecodeProfiler,
        &mut ScalarInverseQuantization,
        &mut ScalarInverseDct,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_prepared_intra_slice_profiled<
    Profiler: DecodeProfiler,
    Quantizer: InverseQuantizationKernel,
    Idct: InverseDctKernel,
>(
    unit: StartCodeUnit<'_>,
    start: crate::IntraSliceStart,
    layout: FrameLayout,
    intra_quantizer_matrix: &IntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    options: PictureBlockCodingOptions,
    dct_type_present: bool,
    picture_structure: crate::PictureStructure,
    concealment_f_code: Option<FrameMotionFCode>,
    frame: &mut [u8],
    profiler: &mut Profiler,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
) -> Result<DecodedIntraSlice, IntraSliceDecodeError> {
    validate_frame_len(layout, frame.len())?;
    let first_macroblock_address = start.macroblock.address;
    let mut header = start.macroblock;
    let mut predictors = [intra_dc_predictor_reset_value(options.dc_precision); 3];
    let mut pmv = PmvState::default();
    let mut macroblock_count = 0_u16;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = reader_at(unit, header.block_bit_offset)?;

    loop {
        if let Some(f_code) = concealment_f_code {
            if picture_structure == crate::PictureStructure::Frame {
                consume_concealment_motion_vector_from_reader(
                    &mut reader,
                    base_offset,
                    f_code,
                    &mut pmv,
                )?;
            } else {
                consume_field_concealment_motion_vector_from_reader(
                    &mut reader,
                    base_offset,
                    f_code,
                    &mut pmv,
                )?;
            }
        }
        decode_and_reconstruct_intra_macroblock_from_reader_profiled(
            IntraMacroblockContext {
                layout,
                matrix: intra_quantizer_matrix,
                quantizer_scale_code: header.quantizer_scale_code,
                scale_type: quantizer_scale_type,
                options,
                picture_structure,
            },
            &mut reader,
            base_offset,
            header.address,
            &mut predictors,
            frame,
            header.dct_type,
            profiler,
            quantizer,
            idct,
        )?;
        macroblock_count += 1;

        if slice_ends_after_reader(&reader, base_offset)? {
            return Ok(DecodedIntraSlice {
                first_macroblock_address,
                last_macroblock_address: header.address,
                macroblock_count,
                quantizer_scale_code: header.quantizer_scale_code,
                next_bit_offset: reader.position(),
            });
        }

        header = parse_next_intra_macroblock_from_reader(
            &mut reader,
            base_offset,
            header.address,
            header.quantizer_scale_code,
            start.macroblock_width,
            start.macroblock_row,
            dct_type_present,
        )?;
    }
}
