#![no_std]
#![doc = "Incremental MPEG-2 video elementary-stream decoding."]

extern crate alloc;

mod anchor_reorder;
mod b_slice;
mod bitreader;
mod block;
mod coded_frame;
mod dc;
mod decoder;
mod error;
mod field_slice;
#[cfg(feature = "visible-hash")]
mod frame_hash;
mod idct;
mod intra_macroblock;
mod intra_options;
mod intra_slice;
mod inverse_quantization;
mod macroblock;
mod motion;
mod output;
mod p_slice;
mod parallel_slice;
mod picture;
mod predicted_slice;
mod profile;
mod reconstruction;
mod sequence;
mod slice_data;
mod start_code;
mod stream;
mod unit;
mod vlc;

pub use bitreader::{BitReader, BitReaderError};
pub use block::{
    IntraBlock, NonIntraBlock, decode_intra_block, decode_intra_block_with_options,
    decode_non_intra_block,
};
pub use coded_frame::{
    CodedFrameKind, CodedFrameSyntax, CodedFrameSyntaxError, CodedPictureInfo, CodedPictureRange,
};
pub use dc::{
    IntraDcCoefficient, IntraDcComponent, decode_intra_dc_block,
    decode_intra_dc_block_with_precision, intra_dc_predictor_reset_value,
};
pub use decoder::{
    DecodeProgress, DecodeStatus, DecodedFrame, FinishProgress, Mpeg2Decoder, StreamEndReason,
    StreamingDecodeError, VideoEvent,
};
pub use error::{
    DecodeError, IncompleteCodedFrameError, IncompleteError, LimitError, LimitKind, MalformedError,
    MalformedKind, StreamExpectation, StreamPosition, SyntaxContext, SyntaxField, UnsupportedError,
    UnsupportedKind,
};
#[cfg(feature = "visible-hash")]
pub use frame_hash::{VisibleFrameHash, VisibleFrameHashError, hash_visible_frame};
pub use idct::{
    IDCT_BASIS_Q15, IDCT_BASIS_Q22, InverseDctKernel, ScalarInverseDct, ScalarQ15InverseDct,
    SpatialBlock, inverse_dct, inverse_dct_dc_only, inverse_dct_non_intra, inverse_dct_q15,
    inverse_dct_q15_dc_only, inverse_dct_q15_non_intra,
};
pub use intra_options::{CoefficientScan, IntraVlcFormat, PictureBlockCodingOptions};
pub use intra_slice::{
    DecodedIntraSlice, IntraSliceContext, IntraSliceDecodeError, decode_intra_slice,
};
pub use inverse_quantization::{
    IntraQuantizationSettings, InverseQuantizationError, InverseQuantizationKernel,
    InverseQuantizedIntraBlock, InverseQuantizedNonIntraBlock, QuantizerScaleType,
    ScalarInverseQuantization, apply_mismatch_control, inverse_quantize_intra_block,
    inverse_quantize_intra_dc_only, inverse_quantize_non_intra_block,
};
pub use macroblock::{IntraMacroblockHeader, IntraSliceStart, parse_intra_slice_start};
pub use output::{
    ExactFrameRate, FieldParity, PictureDuration, PresentationCadence, PresentationInfo,
    VideoFormat,
};
pub use parallel_slice::{
    ParallelSliceError, ParallelSliceJob, ParallelSliceReferences, ParallelSliceResult,
    ParallelSliceWorker,
};
pub use picture::{
    CompositeDisplay, CopyrightExtension, FrameCentreOffset, FrameCentreOffsets, GroupHeader,
    IntraDcPrecision, PictureCodingExtension, PictureCodingFlags, PictureDisplayExtension,
    PictureHeader, QuantMatrixExtension, QuantizerMatrixUpdates, SliceHeader, TimeCode,
    parse_copyright_extension, parse_group_header, parse_picture_coding_extension,
    parse_picture_display_extension, parse_picture_header, parse_quant_matrix_extension,
    parse_slice_header, validate_group_header, validate_picture_subset,
    validate_quant_matrix_extension_subset,
};
pub use predicted_slice::PredictedSliceDecodeError;
pub use profile::{DecodeProfileEvent, DecodeProfileStage, DecodeProfiler, NoopDecodeProfiler};
pub use reconstruction::{
    FrameStorageError, InterMacroblockReconstructionError, IntraMacroblockReconstructionError,
    MotionCompensationKernel, PredictionBlock, ScalarMotionCompensation,
    reconstruct_intra_macroblock,
};
pub use sequence::{
    AspectRatio, ChromaFormat, ColourDescription, ColourPrimaries, FrameRate, IntraQuantizerMatrix,
    IntraQuantizerMatrixError, MatrixCoefficients, NonIntraQuantizerMatrix,
    NonIntraQuantizerMatrixError, SequenceDisplay, SequenceDisplayExtension, SequenceExtension,
    SequenceHeader, SequenceParameters, SequenceVideoFormat, TransferCharacteristics,
    parse_sequence_display_extension, parse_sequence_extension, parse_sequence_header,
    validate_sequence_subset,
};
pub use start_code::{StartCode, StartCodeKind, StartCodeScanner};
pub use stream::{HeaderTraceEvent, Mpeg2HeaderParser};
pub use unit::{StartCodeUnit, StartCodeUnitAssembler};
pub use vlc::{VlcEntry, VlcReadError, VlcTable, VlcTableError};

/// Limits applied before allocating or decoding sequence-controlled data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeLimits {
    /// Maximum visible or coded width.
    pub max_width: u16,
    /// Maximum visible or coded height.
    pub max_height: u16,
    /// Maximum bytes retained for one start-code unit.
    pub max_unit_bytes: usize,
    /// Maximum bytes allocated for one contiguous YUV420 frame.
    pub max_frame_bytes: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_width: 720,
            max_height: 576,
            max_unit_bytes: 512 * 1_024,
            max_frame_bytes: 720 * 576 * 3 / 2,
        }
    }
}

/// MPEG picture coding type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PictureCodingType {
    /// Intra-coded picture.
    I,
    /// Forward-predicted picture.
    P,
    /// Bidirectionally predicted picture.
    B,
}

/// MPEG-2 picture structure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PictureStructure {
    /// Top field only.
    TopField,
    /// Bottom field only.
    BottomField,
    /// Complete frame picture.
    Frame,
}

impl PictureStructure {
    /// Returns the selected field parity, or `None` for a frame picture.
    #[must_use]
    pub const fn field_parity(self) -> Option<FieldParity> {
        match self {
            Self::TopField => Some(FieldParity::Top),
            Self::BottomField => Some(FieldParity::Bottom),
            Self::Frame => None,
        }
    }
}

/// Layout of one planar 8-bit YUV420 frame allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameLayout {
    /// Visible luma width.
    pub visible_width: u16,
    /// Visible luma height.
    pub visible_height: u16,
    /// Allocated luma width after macroblock padding.
    pub coded_width: u16,
    /// Allocated luma height after macroblock padding.
    pub coded_height: u16,
    /// Bytes between adjacent luma rows.
    pub y_stride: usize,
    /// Bytes between adjacent chroma rows.
    pub chroma_stride: usize,
    /// Byte offset of the first Cb sample.
    pub cb_offset: usize,
    /// Byte offset of the first Cr sample.
    pub cr_offset: usize,
    /// Total bytes occupied by all three planes.
    allocation_len: usize,
}

impl FrameLayout {
    /// Builds a macroblock-rounded planar YUV420 layout for a validated sequence.
    ///
    /// # Errors
    ///
    /// Returns a positional limit error before an allocation can exceed
    /// [`DecodeLimits::max_frame_bytes`].
    pub fn for_sequence(
        sequence: SequenceParameters,
        limits: DecodeLimits,
    ) -> Result<Self, DecodeError> {
        let coded_width = round_up_to_macroblock(sequence.width);
        // H.262 (02/2000), second edition, clause 6.3.3: interlaced
        // frame-picture storage contains an even number of macroblock rows.
        let coded_height = if sequence.progressive_sequence {
            round_up_to_macroblock(sequence.height)
        } else {
            round_up_to_interlaced_frame(sequence.height)
        };
        let y_stride = usize::from(coded_width);
        let chroma_stride = y_stride / 2;
        let y_len = y_stride * usize::from(coded_height);
        let chroma_len = chroma_stride * (usize::from(coded_height) / 2);
        let allocation_len = y_len + 2 * chroma_len;
        if allocation_len > limits.max_frame_bytes {
            return Err(LimitError {
                position: sequence.position,
                context: SyntaxContext::SequenceSubset,
                kind: LimitKind::FrameBytes {
                    required: allocation_len,
                    limit: limits.max_frame_bytes,
                },
            }
            .into());
        }

        Ok(Self {
            visible_width: sequence.width,
            visible_height: sequence.height,
            coded_width,
            coded_height,
            y_stride,
            chroma_stride,
            cb_offset: y_len,
            cr_offset: y_len + chroma_len,
            allocation_len,
        })
    }

    /// Total bytes required by contiguous Y, Cb, and Cr planes.
    #[must_use]
    pub const fn allocation_len(self) -> usize {
        self.allocation_len
    }

    /// Visible chroma width, rounded up for 4:2:0 subsampling.
    #[must_use]
    pub const fn visible_chroma_width(self) -> u16 {
        self.visible_width.div_ceil(2)
    }

    /// Visible chroma height, rounded up for 4:2:0 subsampling.
    #[must_use]
    pub const fn visible_chroma_height(self) -> u16 {
        self.visible_height.div_ceil(2)
    }
}

/// Caller-owned storage policy for writable and completed decoded frames.
pub trait FrameStore {
    /// Unique mutable storage used while reconstructing one picture.
    type WritableFrame: AsMut<[u8]>;
    /// Immutable, cloneable handle used by decoder references and output consumers.
    type SharedFrame: Clone + AsRef<[u8]>;
    /// Platform-specific allocation failure.
    type Error;

    /// Tries to allocate storage for exactly one checked frame layout.
    ///
    /// # Errors
    ///
    /// Returns a platform-specific error when allocation fails permanently.
    /// Temporary pool exhaustion is reported as
    /// [`FrameAllocation::TemporarilyUnavailable`] so the decoder can retain the
    /// validated pending picture and retry without consuming more input.
    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<FrameAllocation<Self::WritableFrame>, Self::Error>;

    /// Freezes a completely reconstructed frame into immutable shared storage.
    ///
    /// Implementations must not copy the pixel allocation. Host stores may wrap
    /// the writable owner in a shared allocation; embedded stores may transition
    /// a bounded pool slot from writable to reference-counted read-only state.
    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame;
}

/// Result of one non-blocking frame-store allocation attempt.
#[derive(Debug)]
pub enum FrameAllocation<WritableFrame> {
    /// A unique writable frame is ready for reconstruction.
    Ready(WritableFrame),
    /// The checked layout may be retried after the caller releases storage.
    TemporarilyUnavailable,
}

const fn round_up_to_macroblock(value: u16) -> u16 {
    (value + 15) & !15
}

const fn round_up_to_interlaced_frame(value: u16) -> u16 {
    (value + 31) & !31
}

#[cfg(test)]
mod tests {
    use super::{
        AspectRatio, DecodeError, DecodeLimits, FrameLayout, FrameRate, LimitError, LimitKind,
        SequenceParameters, StreamPosition, SyntaxContext,
    };

    fn parameters(width: u16, height: u16) -> SequenceParameters {
        SequenceParameters {
            position: StreamPosition::byte(100),
            width,
            height,
            bit_rate_value: 1,
            vbv_buffer_size_value: 1,
            intra_quantizer_matrix: super::IntraQuantizerMatrix::DEFAULT,
            non_intra_quantizer_matrix: super::NonIntraQuantizerMatrix::DEFAULT,
            aspect_ratio: AspectRatio::Ratio4By3,
            progressive_sequence: true,
            frame_rate: FrameRate::Fps25,
            frame_rate_extension_n: 0,
            frame_rate_extension_d: 0,
            low_delay: false,
        }
    }

    #[test]
    fn default_limits_cover_pal_dvd_video() {
        let limits = DecodeLimits::default();
        assert_eq!((limits.max_width, limits.max_height), (720, 576));
    }

    #[test]
    fn ntsc_yuv420_allocation_size_is_stable() {
        let layout = FrameLayout::for_sequence(parameters(720, 480), DecodeLimits::default())
            .expect("NTSC layout is within PAL-sized defaults");
        assert_eq!(layout.allocation_len(), 518_400);
        assert_eq!((layout.cb_offset, layout.cr_offset), (345_600, 432_000));
    }

    #[test]
    fn rounds_storage_without_changing_visible_dimensions() {
        let layout = FrameLayout::for_sequence(parameters(17, 17), DecodeLimits::default())
            .expect("tiny layout is valid");
        assert_eq!((layout.visible_width, layout.visible_height), (17, 17));
        assert_eq!((layout.coded_width, layout.coded_height), (32, 32));
        assert_eq!((layout.y_stride, layout.chroma_stride), (32, 16));
        assert_eq!(layout.allocation_len(), 1_536);
        assert_eq!(
            (
                layout.visible_chroma_width(),
                layout.visible_chroma_height()
            ),
            (9, 9)
        );
    }

    #[test]
    fn interlaced_frame_storage_has_an_even_macroblock_row_count() {
        let mut sequence = parameters(17, 33);
        sequence.progressive_sequence = false;
        let layout = FrameLayout::for_sequence(sequence, DecodeLimits::default())
            .expect("tiny interlaced layout is valid");
        assert_eq!((layout.visible_width, layout.visible_height), (17, 33));
        assert_eq!((layout.coded_width, layout.coded_height), (32, 64));
        assert_eq!(layout.allocation_len(), 3_072);
    }

    #[test]
    fn rejects_frame_memory_before_allocation() {
        let limits = DecodeLimits {
            max_frame_bytes: 1_535,
            ..DecodeLimits::default()
        };
        assert_eq!(
            FrameLayout::for_sequence(parameters(17, 17), limits),
            Err(DecodeError::Limit(LimitError {
                position: StreamPosition::byte(100),
                context: SyntaxContext::SequenceSubset,
                kind: LimitKind::FrameBytes {
                    required: 1_536,
                    limit: 1_535,
                },
            }))
        );
    }
}

#[cfg(test)]
#[path = "../tests/support/fixture_bits.rs"]
mod fixture_bits;
