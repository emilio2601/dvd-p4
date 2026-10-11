//! Progressive slice work for a caller-owned worker.
//!
//! A slice resets its DC and motion-vector predictors at its start. The
//! supported progressive slice decoder confines reconstruction to the
//! signalled macroblock row. See ITU-T H.262 (02/2000), clauses 6.2.4,
//! 6.3.16, 7.1, and 7.2.

use crate::{
    FrameLayout, IntraQuantizerMatrix, IntraSliceDecodeError, InverseDctKernel,
    InverseQuantizationKernel, MotionCompensationKernel, NonIntraQuantizerMatrix,
    PictureBlockCodingOptions, PictureCodingExtension, PictureStructure, PredictedSliceDecodeError,
    QuantizerScaleType, SequenceParameters, SliceHeader, StartCode, StartCodeUnit,
    b_slice::{
        BidirectionalReferences, BidirectionalSliceContext,
        decode_prepared_progressive_b_slice_profiled,
    },
    intra_slice::decode_prepared_intra_slice_profiled,
    macroblock::parse_intra_slice_start_for_picture,
    motion::FrameMotionFCode,
    p_slice::{PredictedSliceContext, decode_prepared_progressive_p_slice_profiled},
    predicted_slice::parse_predicted_slice_start,
};

/// A complete slice result from a caller-owned worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParallelSliceResult {
    /// Last reconstructed macroblock address.
    pub last_macroblock_address: u16,
    /// True if a P slice used dual-prime prediction.
    pub used_dual_prime: bool,
}

/// A worker failure. The decoder must not be reused after this error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParallelSliceError {
    /// The worker could not accept or complete a job.
    Unavailable,
    /// The worker rejected intra-slice syntax or reconstruction.
    Intra(IntraSliceDecodeError),
    /// The worker rejected a predicted slice.
    Predicted(PredictedSliceDecodeError),
}

/// Immutable reference handles needed by one progressive slice.
#[derive(Clone, Debug)]
pub enum ParallelSliceReferences<Frame> {
    /// I picture with no reference.
    Intra,
    /// P picture with a preceding anchor.
    Forward(Frame),
    /// B picture with one or two anchors.
    Bidirectional {
        /// Optional preceding anchor.
        past: Option<Frame>,
        /// Following anchor.
        future: Frame,
    },
}

/// Owned picture context for one progressive slice.
///
/// The worker receives the payload separately in caller-owned storage. It
/// must not use the payload after the job has completed.
#[derive(Clone, Debug)]
pub struct ParallelSliceJob<Frame> {
    /// Start code and absolute payload address.
    pub start_code: StartCode,
    /// Parsed slice header.
    pub slice: SliceHeader,
    /// Checked picture layout.
    pub layout: FrameLayout,
    /// Sequence values needed for slice address validation.
    pub sequence: SequenceParameters,
    /// Picture coding controls.
    pub coding: PictureCodingExtension,
    /// Picture intra quantizer matrix.
    pub intra_matrix: IntraQuantizerMatrix,
    /// Picture non-intra quantizer matrix.
    pub non_intra_matrix: NonIntraQuantizerMatrix,
    /// Quantizer-scale mapping.
    pub scale_type: QuantizerScaleType,
    /// Picture block options.
    pub options: PictureBlockCodingOptions,
    /// Immutable reference handles.
    pub references: ParallelSliceReferences<Frame>,
}

impl<Frame: AsRef<[u8]>> ParallelSliceJob<Frame> {
    /// Decodes the job into the caller's private frame buffer.
    ///
    /// The caller must merge only the job's macroblock row after this method
    /// returns successfully. The frame buffer must have `layout` bytes.
    ///
    /// # Errors
    ///
    /// Returns the same syntax and reconstruction errors as serial decoding.
    #[allow(clippy::too_many_lines)]
    pub fn decode<Quantizer, Idct, MotionKernel>(
        &self,
        payload: &[u8],
        frame: &mut [u8],
        quantizer: &mut Quantizer,
        idct: &mut Idct,
        motion_kernel: &mut MotionKernel,
    ) -> Result<ParallelSliceResult, ParallelSliceError>
    where
        Quantizer: InverseQuantizationKernel,
        Idct: InverseDctKernel,
        MotionKernel: MotionCompensationKernel,
    {
        let unit = StartCodeUnit {
            start_code: self.start_code,
            payload,
        };
        quantizer.prepare_matrices(&self.intra_matrix, &self.non_intra_matrix);
        match &self.references {
            ParallelSliceReferences::Intra => {
                let dct_type_present = self.coding.picture_structure == PictureStructure::Frame
                    && !self.coding.flags.frame_pred_frame_dct();
                let start = parse_intra_slice_start_for_picture(
                    unit,
                    self.slice,
                    self.sequence,
                    self.coding.picture_structure,
                    dct_type_present,
                )
                .map_err(|error| ParallelSliceError::Intra(error.into()))?;
                let concealment_f_code = if self.coding.flags.concealment_motion_vectors() {
                    Some(
                        FrameMotionFCode::new(self.coding.f_code[0][0], self.coding.f_code[0][1])
                            .ok_or(ParallelSliceError::Unavailable)?,
                    )
                } else {
                    None
                };
                let decoded = decode_prepared_intra_slice_profiled(
                    unit,
                    start,
                    self.layout,
                    &self.intra_matrix,
                    self.scale_type,
                    self.options,
                    dct_type_present,
                    self.coding.picture_structure,
                    concealment_f_code,
                    frame,
                    &mut crate::NoopDecodeProfiler,
                    quantizer,
                    idct,
                )
                .map_err(ParallelSliceError::Intra)?;
                Ok(ParallelSliceResult {
                    last_macroblock_address: decoded.last_macroblock_address,
                    used_dual_prime: false,
                })
            }
            ParallelSliceReferences::Forward(reference) => {
                let start = parse_predicted_slice_start(unit, self.slice, self.layout)
                    .map_err(|error| ParallelSliceError::Predicted(error.into()))?;
                let decoded = decode_prepared_progressive_p_slice_profiled(
                    unit,
                    self.slice,
                    start,
                    PredictedSliceContext {
                        layout: self.layout,
                        intra_matrix: &self.intra_matrix,
                        non_intra_matrix: &self.non_intra_matrix,
                        scale_type: self.scale_type,
                        options: self.options,
                        coding: self.coding,
                    },
                    frame,
                    reference.as_ref(),
                    &mut crate::NoopDecodeProfiler,
                    quantizer,
                    idct,
                    motion_kernel,
                )
                .map_err(ParallelSliceError::Predicted)?;
                Ok(ParallelSliceResult {
                    last_macroblock_address: decoded.last_macroblock_address,
                    used_dual_prime: decoded.dual_prime_macroblock_count != 0,
                })
            }
            ParallelSliceReferences::Bidirectional { past, future } => {
                let start = parse_predicted_slice_start(unit, self.slice, self.layout)
                    .map_err(|error| ParallelSliceError::Predicted(error.into()))?;
                let decoded = decode_prepared_progressive_b_slice_profiled(
                    unit,
                    self.slice,
                    start,
                    BidirectionalSliceContext {
                        layout: self.layout,
                        intra_matrix: &self.intra_matrix,
                        non_intra_matrix: &self.non_intra_matrix,
                        scale_type: self.scale_type,
                        options: self.options,
                        coding: self.coding,
                    },
                    frame,
                    BidirectionalReferences {
                        forward: past.as_ref().map(AsRef::as_ref),
                        backward: future.as_ref(),
                    },
                    &mut crate::NoopDecodeProfiler,
                    quantizer,
                    idct,
                    motion_kernel,
                )
                .map_err(ParallelSliceError::Predicted)?;
                Ok(ParallelSliceResult {
                    last_macroblock_address: decoded.last_macroblock_address,
                    used_dual_prime: false,
                })
            }
        }
    }
}

/// Caller-owned execution for one progressive slice at a time.
pub trait ParallelSliceWorker<Frame> {
    /// Selects rows with a repeating pattern instead of the default split.
    /// True entries request worker rows. None or an empty pattern uses the
    /// picture-dependent default. Pending work can still require a local row.
    fn row_pattern(&self) -> Option<&[bool]> {
        None
    }

    /// Starts one slice in private frame storage.
    ///
    /// # Errors
    ///
    /// Returns a worker failure if it cannot start the job.
    fn submit(
        &mut self,
        job: ParallelSliceJob<Frame>,
        payload: &[u8],
    ) -> Result<(), ParallelSliceError>;

    /// Waits for the current job and merges only its row into `frame`.
    ///
    /// # Errors
    ///
    /// Returns a worker or slice decode failure.
    fn finish(
        &mut self,
        frame: &mut [u8],
        layout: FrameLayout,
        row: u16,
    ) -> Result<ParallelSliceResult, ParallelSliceError>;

    /// Reclaims any pending job before a stream reset.
    fn reset(&mut self);
}
