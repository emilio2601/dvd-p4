/// Absolute position in an elementary stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamPosition {
    /// Absolute byte offset from the beginning of the stream.
    pub byte_offset: u64,
    /// Bit offset within `byte_offset`, from the most-significant bit.
    pub bit_offset: u8,
}

impl StreamPosition {
    /// Creates a byte-aligned stream position.
    #[must_use]
    pub const fn byte(byte_offset: u64) -> Self {
        Self {
            byte_offset,
            bit_offset: 0,
        }
    }

    /// Adds a relative bit position to a byte-aligned base offset.
    #[must_use]
    pub const fn from_relative_bits(byte_offset: u64, relative_bits: usize) -> Self {
        Self {
            byte_offset: byte_offset.saturating_add((relative_bits / 8) as u64),
            bit_offset: match relative_bits % 8 {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 3,
                4 => 4,
                5 => 5,
                6 => 6,
                _ => 7,
            },
        }
    }
}

/// Syntax area being processed when an error was detected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntaxContext {
    /// Start-code prefix or code byte.
    StartCode,
    /// Bytes retained for one start-code unit.
    StartCodeUnit,
    /// Sequence header syntax.
    SequenceHeader,
    /// Sequence extension syntax.
    SequenceExtension,
    /// Sequence-display extension syntax.
    SequenceDisplayExtension,
    /// Initial supported-subset validation.
    SequenceSubset,
    /// Group-of-pictures header syntax.
    GroupHeader,
    /// Picture header syntax.
    PictureHeader,
    /// Picture-coding extension syntax.
    PictureCodingExtension,
    /// Picture-display extension syntax.
    PictureDisplayExtension,
    /// Copyright extension syntax.
    CopyrightExtension,
    /// Picture-level quantizer-matrix extension syntax and validation.
    QuantMatrixExtension,
    /// Slice header syntax before the first macroblock.
    SliceHeader,
    /// Initial picture supported-subset validation.
    PictureSubset,
    /// Slice coverage across one complete picture.
    PictureData,
    /// Macroblock addressing and mode syntax before block data.
    Macroblock,
    /// Motion-vector codes, residuals, predictors, and marker bits.
    MotionVector,
    /// Transform block coefficient syntax.
    Block,
    /// Elementary-stream unit ordering.
    Stream,
}

/// Named syntax fields used by diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntaxField {
    /// `horizontal_size_value`.
    HorizontalSizeValue,
    /// `vertical_size_value`.
    VerticalSizeValue,
    /// `aspect_ratio_information`.
    AspectRatioInformation,
    /// `frame_rate_code`.
    FrameRateCode,
    /// `frame_rate_extension_n`.
    FrameRateExtensionN,
    /// `frame_rate_extension_d`.
    FrameRateExtensionD,
    /// Combined sequence `bit_rate`.
    BitRate,
    /// Combined sequence `vbv_buffer_size`.
    VbvBufferSize,
    /// Combined sequence horizontal size.
    HorizontalSize,
    /// Combined sequence vertical size.
    VerticalSize,
    /// Derived luminance samples per second.
    LumaSampleRate,
    /// `marker_bit`.
    MarkerBit,
    /// `extension_start_code_identifier`.
    ExtensionIdentifier,
    /// `profile_and_level_indication`.
    ProfileAndLevelIndication,
    /// `constrained_parameters_flag`.
    ConstrainedParametersFlag,
    /// `progressive_sequence`.
    ProgressiveSequence,
    /// `chroma_format`.
    ChromaFormat,
    /// `video_format`.
    VideoFormat,
    /// `colour_primaries`.
    ColourPrimaries,
    /// `transfer_characteristics`.
    TransferCharacteristics,
    /// `matrix_coefficients`.
    MatrixCoefficients,
    /// Sequence quantizer-matrix flags and data.
    QuantizerMatrix,
    /// Group time-code hours.
    TimeCodeHours,
    /// Group time-code minutes.
    TimeCodeMinutes,
    /// Group time-code seconds.
    TimeCodeSeconds,
    /// Group time-code picture count.
    TimeCodePictures,
    /// Group drop-frame flag.
    DropFrameFlag,
    /// `picture_coding_type`.
    PictureCodingType,
    /// `temporal_reference`.
    TemporalReference,
    /// MPEG-1 compatibility forward-vector fields.
    ForwardVectorCode,
    /// MPEG-1 compatibility backward-vector fields.
    BackwardVectorCode,
    /// One `f_code[s][t]` value.
    FCode,
    /// `intra_dc_precision`.
    IntraDcPrecision,
    /// `picture_structure`.
    PictureStructure,
    /// `top_field_first`.
    TopFieldFirst,
    /// `frame_pred_frame_dct`.
    FramePredFrameDct,
    /// `concealment_motion_vectors`.
    ConcealmentMotionVectors,
    /// `q_scale_type`.
    QuantizerScaleType,
    /// `intra_vlc_format`.
    IntraVlcFormat,
    /// `alternate_scan`.
    AlternateScan,
    /// `repeat_first_field`.
    RepeatFirstField,
    /// `chroma_420_type`.
    Chroma420Type,
    /// `progressive_frame`.
    ProgressiveFrame,
    /// Reserved bits in a copyright extension.
    CopyrightReserved,
    /// `copyright_identifier`.
    CopyrightIdentifier,
    /// Combined 64-bit `copyright_number`.
    CopyrightNumber,
    /// `quantiser_scale_code`.
    QuantizerScaleCode,
    /// `slice_picture_id`.
    SlicePictureId,
    /// `macroblock_address_increment`.
    MacroblockAddressIncrement,
    /// Derived absolute `macroblock_address`.
    MacroblockAddress,
    /// `macroblock_type`.
    MacroblockType,
    /// Frame- or field-picture `motion_type`.
    MotionType,
    /// Reference-field selector preceding a field-format motion vector.
    FieldSelect,
    /// Frame-picture transform organization selector.
    DctType,
    /// Six-bit `coded_block_pattern`.
    CodedBlockPattern,
    /// One signed `motion_code` VLC and sign bit.
    MotionCode,
    /// One fixed-width `motion_residual`.
    MotionResidual,
    /// One dual-prime differential motion-vector component.
    DmVector,
    /// `dct_dc_size_luminance`.
    DctDcSizeLuminance,
    /// `dct_dc_size_chrominance`.
    DctDcSizeChrominance,
    /// Derived intra DC coefficient `QFS[0]`.
    IntraDcCoefficient,
    /// Subsequent DCT coefficient VLC.
    DctCoefficient,
    /// Derived scan-order coefficient index.
    DctCoefficientIndex,
    /// Twelve-bit `signed_level` following an escape code.
    DctEscapeLevel,
}

/// Unit required next by the elementary-stream grammar or supported subset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamExpectation {
    /// A sequence header must begin a sequence.
    SequenceHeader,
    /// An MPEG-2 sequence extension must follow its sequence header.
    SequenceExtension,
    /// A picture-coding extension must follow its picture header.
    PictureCodingExtension,
    /// At least one slice must complete the current picture.
    Slice,
    /// The opposite-parity field must complete the current coded frame.
    SecondField,
    /// No units may follow a sequence-end code.
    EndOfStream,
}

/// Input ended before a complete syntax element was available.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IncompleteError {
    /// First position at which more input was required.
    pub position: StreamPosition,
    /// Syntax area that was incomplete.
    pub context: SyntaxContext,
    /// Total bits requested by the failed operation.
    pub needed_bits: usize,
    /// Bits still available at `position`.
    pub remaining_bits: usize,
}

/// Input ended after the first field of a field-picture coded frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IncompleteCodedFrameError {
    /// Absolute EOF position where the opposite-parity field was required.
    pub position: StreamPosition,
    /// Unit required to complete the coded frame.
    pub expected: StreamExpectation,
}

/// Reason valid syntax rules were violated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MalformedKind {
    /// A required one-bit marker was zero.
    ExpectedMarkerBit,
    /// Alignment or start-code padding contained a one bit.
    NonZeroPadding,
    /// A field used a reserved value.
    ReservedValue {
        /// Field containing the reserved value.
        field: SyntaxField,
        /// Observed raw value.
        value: u32,
    },
    /// A field that must be non-zero was zero.
    ZeroValue {
        /// Field containing zero.
        field: SyntaxField,
    },
    /// A field differs from the value required by MPEG-2 semantics.
    ExpectedValue {
        /// Field containing the unexpected value.
        field: SyntaxField,
        /// Required raw value.
        expected: u32,
        /// Observed raw value.
        actual: u32,
    },
    /// A syntactically represented value is forbidden in the current mode.
    ForbiddenValue {
        /// Field containing the forbidden value.
        field: SyntaxField,
        /// Observed raw value.
        value: u32,
    },
    /// The unit had a different start-code kind than the parser requires.
    UnexpectedStartCode {
        /// Expected start-code byte.
        expected: u8,
        /// Observed start-code byte.
        actual: u8,
    },
    /// Parsed metadata belongs to a different start-code unit.
    MismatchedPayloadOffset {
        /// Payload offset recorded by the parsed metadata.
        expected: u64,
        /// Payload offset of the supplied unit.
        actual: u64,
    },
    /// A start-code unit appeared where another unit was required.
    UnexpectedUnit {
        /// Unit required by the current stream state.
        expected: StreamExpectation,
        /// Observed start-code byte.
        actual: u8,
    },
    /// A slice begins in macroblocks already reconstructed for this picture.
    OverlappingSlice {
        /// First macroblock address named by the new slice.
        first_address: u16,
        /// First address not yet reconstructed before the new slice.
        next_uncovered_address: u16,
    },
    /// Restricted slice structure left a macroblock region uncovered.
    MissingMacroblocks {
        /// First uncovered macroblock address.
        first_address: u16,
        /// Number of consecutive uncovered macroblocks.
        count: u16,
    },
    /// A VLC prefix cannot name a value in its selected syntax table.
    InvalidVlc {
        /// Syntax field using the VLC table.
        field: SyntaxField,
        /// Bits sufficient to reject the prefix.
        examined_bits: u8,
    },
    /// A decoded or derived value lies outside its permitted interval.
    ValueOutOfRange {
        /// Field containing the out-of-range value.
        field: SyntaxField,
        /// Inclusive minimum value.
        minimum: u32,
        /// Inclusive maximum value.
        maximum: u32,
        /// Observed value.
        actual: u32,
    },
    /// A signed decoded or derived value lies outside its permitted interval.
    SignedValueOutOfRange {
        /// Field containing the out-of-range value.
        field: SyntaxField,
        /// Inclusive minimum value.
        minimum: i32,
        /// Inclusive maximum value.
        maximum: i32,
        /// Observed value.
        actual: i32,
    },
}

/// Complete input that violates MPEG-2 syntax constraints.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MalformedError {
    /// Position of the violating field or bit.
    pub position: StreamPosition,
    /// Syntax area containing the violation.
    pub context: SyntaxContext,
    /// Specific violation.
    pub kind: MalformedKind,
}

/// Configured or representational bound that was exceeded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LimitKind {
    /// A start-code unit retained more payload bytes than allowed.
    UnitBytes {
        /// Configured maximum payload length.
        limit: usize,
        /// Length that the assembler attempted to retain.
        attempted: usize,
    },
    /// Combined sequence dimensions exceeded configured limits.
    Dimensions {
        /// Parsed horizontal size.
        width: u16,
        /// Parsed vertical size.
        height: u16,
        /// Configured maximum horizontal size.
        max_width: u16,
        /// Configured maximum vertical size.
        max_height: u16,
    },
    /// One contiguous planar frame exceeded its configured allocation bound.
    FrameBytes {
        /// Required Y, Cb, and Cr allocation size.
        required: usize,
        /// Configured maximum frame allocation size.
        limit: usize,
    },
}

/// Input or output exceeded an explicit decoder limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LimitError {
    /// Position of the field or byte that exceeded the limit.
    pub position: StreamPosition,
    /// Syntax area where the limit applies.
    pub context: SyntaxContext,
    /// Specific bound and observed value.
    pub kind: LimitKind,
}

/// Valid MPEG syntax outside the current decoder subset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnsupportedKind {
    /// An MPEG-1 sequence has no MPEG-2 sequence extension.
    Mpeg1Sequence,
    /// Profile or level differs from Main Profile/Main Level.
    ProfileAndLevel {
        /// Raw `profile_and_level_indication` byte.
        indication: u8,
    },
    /// A syntactically valid value is disallowed by Main Profile/Main Level.
    ProfileValue {
        /// Field constrained by the signalled profile and level.
        field: SyntaxField,
        /// Observed raw or derived value.
        value: u64,
    },
    /// A Main Profile/Main Level parameter exceeded its normative maximum.
    ProfileLimit {
        /// Field constrained by the signalled profile and level.
        field: SyntaxField,
        /// Observed raw or derived value.
        value: u64,
        /// Main Profile/Main Level maximum.
        maximum: u64,
    },
    /// Interlaced sequences are not yet decoded.
    InterlacedSequence,
    /// Chroma format differs from 4:2:0.
    ChromaFormat {
        /// Raw `chroma_format` value.
        value: u8,
    },
    /// The extension identifier names syntax not handled by this parser.
    Extension {
        /// Raw four-bit extension identifier.
        identifier: u8,
    },
    /// A start-code kind is outside the current parser subset.
    StartCode {
        /// Observed start-code byte.
        code: u8,
    },
    /// A picture field is valid MPEG-2 syntax but outside the supported subset.
    PictureValue {
        /// Unsupported picture field.
        field: SyntaxField,
        /// Observed raw value.
        value: u32,
    },
}

/// Valid input that the current milestone deliberately does not decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnsupportedError {
    /// Position of the unsupported signalling field.
    pub position: StreamPosition,
    /// Syntax area containing the unsupported feature.
    pub context: SyntaxContext,
    /// Feature outside the accepted subset.
    pub kind: UnsupportedKind,
}

/// Top-level typed MPEG-2 failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    /// More bytes are required to complete the syntax.
    Incomplete(IncompleteError),
    /// A syntactically complete first field was not followed by its pair.
    IncompleteCodedFrame(IncompleteCodedFrameError),
    /// Complete bytes violate MPEG-2 syntax.
    Malformed(MalformedError),
    /// An explicit decoder bound was exceeded.
    Limit(LimitError),
    /// Valid syntax is outside the current supported subset.
    Unsupported(UnsupportedError),
}

impl DecodeError {
    /// Absolute position associated with the failure.
    #[must_use]
    pub const fn position(self) -> StreamPosition {
        match self {
            Self::Incomplete(error) => error.position,
            Self::IncompleteCodedFrame(error) => error.position,
            Self::Malformed(error) => error.position,
            Self::Limit(error) => error.position,
            Self::Unsupported(error) => error.position,
        }
    }
}

impl From<IncompleteError> for DecodeError {
    fn from(error: IncompleteError) -> Self {
        Self::Incomplete(error)
    }
}

impl From<IncompleteCodedFrameError> for DecodeError {
    fn from(error: IncompleteCodedFrameError) -> Self {
        Self::IncompleteCodedFrame(error)
    }
}

impl From<MalformedError> for DecodeError {
    fn from(error: MalformedError) -> Self {
        Self::Malformed(error)
    }
}

impl From<LimitError> for DecodeError {
    fn from(error: LimitError) -> Self {
        Self::Limit(error)
    }
}

impl From<UnsupportedError> for DecodeError {
    fn from(error: UnsupportedError) -> Self {
        Self::Unsupported(error)
    }
}

#[cfg(test)]
mod tests {
    use super::{DecodeError, IncompleteError, StreamPosition, SyntaxContext};

    #[test]
    fn relative_bit_positions_normalize_to_byte_and_bit() {
        assert_eq!(
            StreamPosition::from_relative_bits(100, 19),
            StreamPosition {
                byte_offset: 102,
                bit_offset: 3,
            }
        );
    }

    #[test]
    fn aggregate_error_preserves_position() {
        let error = DecodeError::from(IncompleteError {
            position: StreamPosition::byte(7),
            context: SyntaxContext::StartCode,
            needed_bits: 8,
            remaining_bits: 0,
        });
        assert_eq!(error.position(), StreamPosition::byte(7));
    }
}
