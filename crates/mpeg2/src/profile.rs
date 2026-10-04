//! Optional decoder-stage observation without platform clocks or I/O.

use crate::{CodedFrameSyntax, PresentationInfo};

/// Decoder operations, including nested detail within the coefficient stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeProfileStage {
    /// One completed start-code unit, including header and picture work.
    UnitProcess,
    /// Syntax and state checks for one completed start-code unit.
    HeaderProcess,
    /// Prepare quantizer matrices before one slice is decoded.
    MatrixPreparation,
    /// Picture setup or one complete slice, outside input and output waits.
    PictureWork,
    /// One complete intra slice, including all nested macroblock stages.
    IntraSliceDecode,
    /// DC and AC coefficient syntax, including VLC lookup and inverse scan.
    IntraCoefficientDecode,
    /// Initialization of one dense 64-coefficient intra-block buffer.
    IntraCoefficientBlockClear,
    /// Luminance or chrominance DC-size VLC lookup.
    IntraDcSizeVlc,
    /// DC differential decoding, predictor validation, and predictor commit.
    IntraDcDifferential,
    /// One AC end-of-block, escape, or run-level VLC lookup.
    IntraAcVlc,
    /// AC sign-bit or escape run-and-level payload decoding.
    IntraAcPayload,
    /// Bounds-checked inverse-scan placement of one AC coefficient.
    IntraCoefficientPlacement,
    /// Inverse quantization, saturation, and mismatch control.
    InverseQuantization,
    /// The scalar eight-by-eight inverse discrete cosine transform.
    InverseDct,
    /// Placement and saturation of six spatial blocks into frame storage.
    IntraSamplePlacement,
    /// One complete progressive P- or B-picture slice.
    PredictedSliceDecode,
    /// Macroblock-type VLC lookup for one explicit P- or B-picture macroblock.
    PredictedMacroblockModeDecode,
    /// Coded-block-pattern VLC lookup for one inter macroblock.
    CodedBlockPatternDecode,
    /// Motion-vector syntax decoding and predictor reconstruction.
    MotionVectorDecode,
    /// Complete residual-block dispatch, including its nested kernel stages.
    NonIntraResidualDecode,
    /// Initialization of six spatial residual blocks for one inter macroblock.
    NonIntraResidualBufferInitialize,
    /// Run-level syntax and inverse-scan placement for one non-intra block.
    NonIntraCoefficientDecode,
    /// Repositioning the predicted-slice reader after one residual block.
    NonIntraReaderRebase,
    /// One coded slot in the six-block residual dispatch loop.
    NonIntraCodedBlockDispatch,
    /// One uncoded slot in the six-block residual dispatch loop.
    NonIntraUncodedBlockDispatch,
    /// Traversal of all six coded and uncoded residual-block slots.
    NonIntraResidualBlockLoop,
    /// Inverse quantization and mismatch control for one non-intra block.
    NonIntraInverseQuantization,
    /// Inverse DCT for one non-intra residual block.
    NonIntraInverseDct,
    /// Prediction, interpolation, averaging, and residual sample addition.
    InterReconstruction,
    /// Bounds checking and address planning for frame-picture prediction.
    InterPredictionPlanning,
    /// Checked frame-picture prediction or bidirectional averaging kernel.
    InterPredictionKernel,
    /// Addition and saturation of six spatial residual blocks.
    InterResidualAddition,
    /// Check whether the current explicit macroblock terminates its slice.
    PredictedSliceTerminationCheck,
    /// Macroblock-address-increment VLC lookup between explicit macroblocks.
    MacroblockAddressIncrementDecode,
}

/// Count-only events useful for explaining decoder-stage timing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeProfileEvent {
    /// A nine-bit luminance DC-size code used the scalar fallback.
    IntraDcLumaNineBitCode,
    /// A nine-bit chrominance DC-size code used the scalar fallback.
    IntraDcChromaNineBitCode,
    /// A ten-bit chrominance DC-size code used the scalar fallback.
    IntraDcChromaTenBitCode,
    /// An AC code was resolved by the ten-bit primary lookup.
    IntraAcPrimaryCode,
    /// An AC code required more than ten bits.
    IntraAcLongCode,
    /// An AC end-of-block symbol was decoded.
    IntraAcEndOfBlock,
    /// An AC escape symbol was decoded.
    IntraAcEscape,
    /// An AC run-level symbol was decoded.
    IntraAcRunLevel,
    /// An intra macroblock was decoded inside a P or B picture.
    PredictedIntraMacroblock,
    /// An explicit inter macroblock was decoded inside a P or B picture.
    PredictedInterMacroblock,
    /// An address increment reconstructed one skipped inter macroblock.
    PredictedSkippedMacroblock,
    /// One coded non-intra residual block was present.
    NonIntraCodedBlock,
    /// One frame-predicted macroblock used a single temporal direction.
    InterUnidirectionalMacroblock,
    /// One frame-predicted macroblock averaged forward and backward directions.
    InterBidirectionalMacroblock,
    /// One luma or chroma prediction plan used integer-sample addressing.
    InterPredictionIntegerPhase,
    /// One prediction plan used horizontal half-sample interpolation.
    InterPredictionHorizontalPhase,
    /// One prediction plan used vertical half-sample interpolation.
    InterPredictionVerticalPhase,
    /// One prediction plan used diagonal half-sample interpolation.
    InterPredictionDiagonalPhase,
}

/// Receives paired decoder-stage boundaries.
///
/// Implementations own any clock, counter, or storage policy. The decoder
/// invokes `end` for a stage before propagating an error from that stage.
pub trait DecodeProfiler {
    /// Marks the first coded picture of a frame before picture setup.
    fn picture_started(&mut self) {}

    /// Marks entry into `stage`.
    fn begin(&mut self, stage: DecodeProfileStage);

    /// Marks exit from the matching `stage`.
    fn end(&mut self, stage: DecodeProfileStage);

    /// Reports one coded frame before presentation-order reordering.
    fn frame_completed(&mut self, _syntax: &CodedFrameSyntax, _presentation: PresentationInfo) {}

    /// Discards work for an incomplete picture after a decoder reset.
    fn stream_reset(&mut self) {}

    /// Records one untimed occurrence of `event`.
    fn event(&mut self, _event: DecodeProfileEvent) {}

    /// Records the number of nonzero coefficients in one decoded intra block.
    fn intra_block_density(&mut self, _non_zero_count: u8) {}

    /// Records the number of coded coefficients in one non-intra block before
    /// mismatch control possibly toggles coefficient 63.
    fn non_intra_block_density(&mut self, _non_zero_count: u8) {}

    /// Records the compressed payload storage of one complete slice unit.
    fn slice_payload(&mut self, _payload: &[u8]) {}

    /// Identifies the coded macroblock row before its slice work begins.
    fn slice_row(&mut self, _macroblock_row: u16) {}

    /// Records the coded residual block count and luma DCT layout of one
    /// frame-predicted macroblock.
    fn inter_macroblock_residual_density(&mut self, _coded_blocks: u8, _field_dct: bool) {}
}

/// Zero-sized profiler used by the normal decoder constructor.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoopDecodeProfiler;

impl DecodeProfiler for NoopDecodeProfiler {
    #[inline(always)]
    fn begin(&mut self, _stage: DecodeProfileStage) {}

    #[inline(always)]
    fn end(&mut self, _stage: DecodeProfileStage) {}
}
