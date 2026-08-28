//! Group, picture, picture-coding-extension, and slice syntax from ITU-T
//! H.262 (02/2000), clauses 6.2.2.6, 6.2.3 through 6.2.4, 6.3.8 through
//! 6.3.12, 6.3.15, and 6.3.16.

use crate::{
    BitReader, DecodeError, FrameRate, IntraQuantizerMatrix, MalformedError, MalformedKind,
    NonIntraQuantizerMatrix, PictureCodingType, PictureStructure, SequenceParameters,
    StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField, UnsupportedError, UnsupportedKind,
    sequence::{
        malformed_reserved, malformed_zero, position_from, read_bits, read_bool, read_marker,
        read_matrix, read_u8, read_u16, require_start_code, require_zero_tail,
        validate_intra_matrix_download, validate_non_intra_matrix_download,
    },
};

const PICTURE_START_CODE: u8 = 0x00;
const EXTENSION_START_CODE: u8 = 0xb5;
const GROUP_START_CODE: u8 = 0xb8;
const COPYRIGHT_EXTENSION_IDENTIFIER: u8 = 4;
const PICTURE_DISPLAY_EXTENSION_IDENTIFIER: u8 = 7;
const PICTURE_CODING_EXTENSION_IDENTIFIER: u8 = 8;
const QUANT_MATRIX_EXTENSION_IDENTIFIER: u8 = 3;

/// Group-of-pictures time code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeCode {
    /// Drop-frame counting is enabled.
    pub drop_frame: bool,
    /// Hours in the range 0 through 23.
    pub hours: u8,
    /// Minutes in the range 0 through 59.
    pub minutes: u8,
    /// Seconds in the range 0 through 59.
    pub seconds: u8,
    /// Picture count in the range 0 through 59.
    pub pictures: u8,
}

/// Parsed group-of-pictures header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GroupHeader {
    /// Absolute position of `time_code`.
    pub position: StreamPosition,
    /// Group time code.
    pub time_code: TimeCode,
    /// Whether leading B-pictures avoid prediction from the previous group.
    pub closed_gop: bool,
    /// Whether editing removed a prediction reference.
    pub broken_link: bool,
}

/// Parsed picture header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PictureHeader {
    /// Absolute position of `temporal_reference`.
    pub position: StreamPosition,
    /// Ten-bit display-order reference.
    pub temporal_reference: u16,
    /// I, P, or B picture coding type.
    pub coding_type: PictureCodingType,
    /// VBV delay in 90 kHz periods, or `0xffff`.
    pub vbv_delay: u16,
    /// Reserved extra-information bytes consumed and ignored.
    pub extra_information_bytes: usize,
}

/// Intra DC coefficient precision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntraDcPrecision {
    /// Eight-bit precision, syntax value zero.
    EightBit,
    /// Nine-bit precision, syntax value one.
    NineBit,
    /// Ten-bit precision, syntax value two.
    TenBit,
    /// Eleven-bit precision, syntax value three.
    ElevenBit,
}

impl IntraDcPrecision {
    /// Raw two-bit syntax value.
    #[must_use]
    pub const fn syntax_value(self) -> u8 {
        match self {
            Self::EightBit => 0,
            Self::NineBit => 1,
            Self::TenBit => 2,
            Self::ElevenBit => 3,
        }
    }
}

/// Optional analogue composite-display metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompositeDisplay {
    /// PAL `v_axis` sign.
    pub v_axis: bool,
    /// Field number in a PAL or NTSC field sequence.
    pub field_sequence: u8,
    /// Whether the sub-carrier/line relationship is incorrect.
    pub sub_carrier: bool,
    /// Seven-bit burst amplitude.
    pub burst_amplitude: u8,
    /// Eight-bit sub-carrier phase.
    pub sub_carrier_phase: u8,
}

/// Packed boolean fields from a picture-coding extension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PictureCodingFlags(u16);

impl PictureCodingFlags {
    const TOP_FIELD_FIRST: u16 = 1 << 0;
    const FRAME_PRED_FRAME_DCT: u16 = 1 << 1;
    const CONCEALMENT_MOTION_VECTORS: u16 = 1 << 2;
    const Q_SCALE_TYPE: u16 = 1 << 3;
    const INTRA_VLC_FORMAT: u16 = 1 << 4;
    const ALTERNATE_SCAN: u16 = 1 << 5;
    const REPEAT_FIRST_FIELD: u16 = 1 << 6;
    const CHROMA_420_TYPE: u16 = 1 << 7;
    const PROGRESSIVE_FRAME: u16 = 1 << 8;

    const fn contains(self, mask: u16) -> bool {
        self.0 & mask != 0
    }

    #[cfg(test)]
    pub(crate) const fn from_test_bits(bits: u16) -> Self {
        Self(bits)
    }

    /// Top field is output first.
    #[must_use]
    pub const fn top_field_first(self) -> bool {
        self.contains(Self::TOP_FIELD_FIRST)
    }

    /// Only frame prediction and frame DCT are used.
    #[must_use]
    pub const fn frame_pred_frame_dct(self) -> bool {
        self.contains(Self::FRAME_PRED_FRAME_DCT)
    }

    /// Intra macroblocks carry concealment motion vectors.
    #[must_use]
    pub const fn concealment_motion_vectors(self) -> bool {
        self.contains(Self::CONCEALMENT_MOTION_VECTORS)
    }

    /// Non-linear quantizer scale mapping is selected.
    #[must_use]
    pub const fn q_scale_type(self) -> bool {
        self.contains(Self::Q_SCALE_TYPE)
    }

    /// Alternate intra coefficient VLC table is selected.
    #[must_use]
    pub const fn intra_vlc_format(self) -> bool {
        self.contains(Self::INTRA_VLC_FORMAT)
    }

    /// Alternate vertical scan is selected.
    #[must_use]
    pub const fn alternate_scan(self) -> bool {
        self.contains(Self::ALTERNATE_SCAN)
    }

    /// A field or progressive frame is repeated for presentation.
    #[must_use]
    pub const fn repeat_first_field(self) -> bool {
        self.contains(Self::REPEAT_FIRST_FIELD)
    }

    /// Historical 4:2:0 progressive chroma flag.
    #[must_use]
    pub const fn chroma_420_type(self) -> bool {
        self.contains(Self::CHROMA_420_TYPE)
    }

    /// The reconstructed frame is progressive.
    #[must_use]
    pub const fn progressive_frame(self) -> bool {
        self.contains(Self::PROGRESSIVE_FRAME)
    }
}

/// Parsed picture-coding extension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PictureCodingExtension {
    /// Absolute position of the extension identifier.
    pub position: StreamPosition,
    /// Motion-vector range codes indexed as `[direction][axis]`.
    pub f_code: [[u8; 2]; 2],
    /// Intra DC precision.
    pub intra_dc_precision: IntraDcPrecision,
    /// Field or frame picture structure.
    pub picture_structure: PictureStructure,
    /// Packed boolean syntax fields.
    pub flags: PictureCodingFlags,
    /// Optional analogue composite-display metadata.
    pub composite_display: Option<CompositeDisplay>,
}

/// One signed frame-centre displacement in sixteenths of a sample or frame line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameCentreOffset {
    /// Horizontal displacement in units of one sixteenth of a sample.
    pub horizontal: i16,
    /// Vertical displacement in units of one sixteenth of a frame line.
    pub vertical: i16,
}

/// The one, two, or three offsets carried by a picture-display extension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameCentreOffsets {
    /// One decoded-field display position.
    One([FrameCentreOffset; 1]),
    /// Two decoded-field display positions.
    Two([FrameCentreOffset; 2]),
    /// Three decoded-field display positions.
    Three([FrameCentreOffset; 3]),
}

impl FrameCentreOffsets {
    /// Returns the offsets in display order.
    #[must_use]
    pub const fn as_slice(&self) -> &[FrameCentreOffset] {
        match self {
            Self::One(offsets) => offsets,
            Self::Two(offsets) => offsets,
            Self::Three(offsets) => offsets,
        }
    }
}

/// Parsed picture-specific display-position metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PictureDisplayExtension {
    /// Absolute position of the extension identifier.
    pub position: StreamPosition,
    /// Frame-centre offsets in decoded-field display order.
    pub frame_centre_offsets: FrameCentreOffsets,
}

/// Parsed copyright metadata applying to following coded pictures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CopyrightExtension {
    /// Absolute position of the extension identifier.
    pub position: StreamPosition,
    /// Whether following source material is identified as copyrighted.
    pub copyright_flag: bool,
    /// Registered eight-bit work-identifier namespace.
    pub copyright_identifier: u8,
    /// Whether the material is an original rather than a copy.
    pub original: bool,
    /// Combined 64-bit copyright number.
    pub copyright_number: u64,
}

/// Parsed picture-level quantizer-matrix downloads in transmitted order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuantMatrixExtension {
    /// Absolute position of the extension identifier.
    pub position: StreamPosition,
    /// Optional common intra matrix in default-zigzag transmitted order.
    pub intra_quantizer_matrix: Option<[u8; 64]>,
    /// Optional common non-intra matrix in transmitted order.
    pub non_intra_quantizer_matrix: Option<[u8; 64]>,
    /// Optional separate chroma intra matrix in transmitted order.
    pub chroma_intra_quantizer_matrix: Option<[u8; 64]>,
    /// Optional separate chroma non-intra matrix in transmitted order.
    pub chroma_non_intra_quantizer_matrix: Option<[u8; 64]>,
}

/// Validated common 4:2:0 quantizer-matrix replacements.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuantizerMatrixUpdates {
    /// Replacement intra matrix, when downloaded.
    pub intra: Option<IntraQuantizerMatrix>,
    /// Replacement non-intra matrix, when downloaded.
    pub non_intra: Option<NonIntraQuantizerMatrix>,
}

/// Parsed slice syntax before the first macroblock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SliceHeader {
    /// Absolute position of the first payload bit.
    pub position: StreamPosition,
    /// Zero-based macroblock row containing the first macroblock.
    pub macroblock_row: u16,
    /// Initial five-bit quantizer scale code.
    pub quantizer_scale_code: u8,
    /// Whether every macroblock in the slice may be intra-coded.
    pub intra_slice: bool,
    /// Optional application-defined picture identifier.
    pub slice_picture_id: Option<u8>,
    /// Reserved extra-information bytes consumed and ignored.
    pub extra_information_bytes: usize,
    /// Bit position, relative to the payload, of the first macroblock.
    pub macroblock_bit_offset: usize,
}

/// Parses a group-of-pictures header.
///
/// # Errors
///
/// Returns positional incomplete or malformed syntax errors.
pub fn parse_group_header(unit: StartCodeUnit<'_>) -> Result<GroupHeader, DecodeError> {
    require_start_code(unit, GROUP_START_CODE, SyntaxContext::GroupHeader)?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);

    let drop_frame = read_bool(&mut reader, base_offset, SyntaxContext::GroupHeader)?;
    let hours = read_u8(&mut reader, 5, base_offset, SyntaxContext::GroupHeader)?;
    validate_range(
        hours,
        23,
        base_offset,
        1,
        SyntaxContext::GroupHeader,
        SyntaxField::TimeCodeHours,
    )?;
    let minutes = read_u8(&mut reader, 6, base_offset, SyntaxContext::GroupHeader)?;
    validate_range(
        minutes,
        59,
        base_offset,
        6,
        SyntaxContext::GroupHeader,
        SyntaxField::TimeCodeMinutes,
    )?;
    read_marker(&mut reader, base_offset, SyntaxContext::GroupHeader)?;
    let seconds = read_u8(&mut reader, 6, base_offset, SyntaxContext::GroupHeader)?;
    validate_range(
        seconds,
        59,
        base_offset,
        13,
        SyntaxContext::GroupHeader,
        SyntaxField::TimeCodeSeconds,
    )?;
    let pictures = read_u8(&mut reader, 6, base_offset, SyntaxContext::GroupHeader)?;
    validate_range(
        pictures,
        59,
        base_offset,
        19,
        SyntaxContext::GroupHeader,
        SyntaxField::TimeCodePictures,
    )?;
    let closed_gop = read_bool(&mut reader, base_offset, SyntaxContext::GroupHeader)?;
    let broken_link = read_bool(&mut reader, base_offset, SyntaxContext::GroupHeader)?;
    require_zero_tail(&mut reader, base_offset, SyntaxContext::GroupHeader)?;

    Ok(GroupHeader {
        position: StreamPosition::byte(base_offset),
        time_code: TimeCode {
            drop_frame,
            hours,
            minutes,
            seconds,
            pictures,
        },
        closed_gop,
        broken_link,
    })
}

/// Validates group metadata that depends on the active sequence frame rate.
///
/// # Errors
///
/// Returns a malformed error when drop-frame counting is used at a frame rate
/// other than 30 000 / 1001 Hz.
pub fn validate_group_header(
    group: &GroupHeader,
    frame_rate: FrameRate,
) -> Result<(), DecodeError> {
    if group.time_code.drop_frame && frame_rate != FrameRate::Fps29_97 {
        return Err(MalformedError {
            position: group.position,
            context: SyntaxContext::GroupHeader,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::DropFrameFlag,
                expected: 0,
                actual: 1,
            },
        }
        .into());
    }
    Ok(())
}

/// Parses a picture header while consuming reserved extra-information bytes.
///
/// # Errors
///
/// Returns positional incomplete or malformed syntax errors.
pub fn parse_picture_header(unit: StartCodeUnit<'_>) -> Result<PictureHeader, DecodeError> {
    require_start_code(unit, PICTURE_START_CODE, SyntaxContext::PictureHeader)?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);

    let temporal_reference = read_u16(&mut reader, 10, base_offset, SyntaxContext::PictureHeader)?;
    let coding_value = read_u8(&mut reader, 3, base_offset, SyntaxContext::PictureHeader)?;
    let coding_type = match coding_value {
        1 => PictureCodingType::I,
        2 => PictureCodingType::P,
        3 => PictureCodingType::B,
        value => {
            return Err(malformed_reserved(
                base_offset,
                10,
                SyntaxContext::PictureHeader,
                SyntaxField::PictureCodingType,
                u32::from(value),
            ));
        }
    };
    let vbv_delay = read_u16(&mut reader, 16, base_offset, SyntaxContext::PictureHeader)?;

    if matches!(coding_type, PictureCodingType::P | PictureCodingType::B) {
        read_legacy_vector_code(&mut reader, base_offset, 29, SyntaxField::ForwardVectorCode)?;
    }
    if coding_type == PictureCodingType::B {
        read_legacy_vector_code(
            &mut reader,
            base_offset,
            33,
            SyntaxField::BackwardVectorCode,
        )?;
    }
    let extra_information_bytes =
        read_extra_information(&mut reader, base_offset, SyntaxContext::PictureHeader)?;
    require_zero_tail(&mut reader, base_offset, SyntaxContext::PictureHeader)?;

    Ok(PictureHeader {
        position: StreamPosition::byte(base_offset),
        temporal_reference,
        coding_type,
        vbv_delay,
        extra_information_bytes,
    })
}

/// Parses a picture-coding extension.
///
/// # Errors
///
/// Returns positional incomplete, malformed, or unsupported-extension errors.
pub fn parse_picture_coding_extension(
    unit: StartCodeUnit<'_>,
) -> Result<PictureCodingExtension, DecodeError> {
    require_start_code(
        unit,
        EXTENSION_START_CODE,
        SyntaxContext::PictureCodingExtension,
    )?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    let identifier = read_u8(
        &mut reader,
        4,
        base_offset,
        SyntaxContext::PictureCodingExtension,
    )?;
    if identifier != PICTURE_CODING_EXTENSION_IDENTIFIER {
        return Err(UnsupportedError {
            position: StreamPosition::byte(base_offset),
            context: SyntaxContext::PictureCodingExtension,
            kind: UnsupportedKind::Extension { identifier },
        }
        .into());
    }

    let (f_code, intra_dc_precision, picture_structure) =
        read_picture_coding_fields(&mut reader, base_offset)?;
    let (flags, composite_display) = read_picture_coding_flags(&mut reader, base_offset)?;
    require_zero_tail(
        &mut reader,
        base_offset,
        SyntaxContext::PictureCodingExtension,
    )?;

    Ok(PictureCodingExtension {
        position: StreamPosition::byte(base_offset),
        f_code,
        intra_dc_precision,
        picture_structure,
        flags,
        composite_display,
    })
}

/// Parses picture-specific display-position metadata.
///
/// The number of transmitted offsets is derived from the active sequence and
/// validated picture-coding fields as specified by H.262 clause 6.3.12. The
/// caller remains responsible for enforcing the clause's requirement that a
/// sequence-display extension followed the active sequence header.
///
/// # Errors
///
/// Returns positional incomplete, malformed, or unsupported-extension errors.
pub fn parse_picture_display_extension(
    unit: StartCodeUnit<'_>,
    progressive_sequence: bool,
    coding: PictureCodingExtension,
) -> Result<PictureDisplayExtension, DecodeError> {
    const CONTEXT: SyntaxContext = SyntaxContext::PictureDisplayExtension;
    require_start_code(unit, EXTENSION_START_CODE, CONTEXT)?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    let identifier = read_u8(&mut reader, 4, base_offset, CONTEXT)?;
    if identifier != PICTURE_DISPLAY_EXTENSION_IDENTIFIER {
        return Err(UnsupportedError {
            position: StreamPosition::byte(base_offset),
            context: CONTEXT,
            kind: UnsupportedKind::Extension { identifier },
        }
        .into());
    }

    let count = frame_centre_offset_count(progressive_sequence, coding);
    let mut offsets = [FrameCentreOffset::default(); 3];
    for offset in offsets.iter_mut().take(count) {
        let horizontal = read_u16(&mut reader, 16, base_offset, CONTEXT)?;
        read_marker(&mut reader, base_offset, CONTEXT)?;
        let vertical = read_u16(&mut reader, 16, base_offset, CONTEXT)?;
        read_marker(&mut reader, base_offset, CONTEXT)?;
        *offset = FrameCentreOffset {
            horizontal: i16::from_be_bytes(horizontal.to_be_bytes()),
            vertical: i16::from_be_bytes(vertical.to_be_bytes()),
        };
    }
    require_zero_tail(&mut reader, base_offset, CONTEXT)?;

    let frame_centre_offsets = match count {
        1 => FrameCentreOffsets::One([offsets[0]]),
        2 => FrameCentreOffsets::Two([offsets[0], offsets[1]]),
        3 => FrameCentreOffsets::Three(offsets),
        _ => unreachable!("H.262 defines one through three frame-centre offsets"),
    };
    Ok(PictureDisplayExtension {
        position: StreamPosition::byte(base_offset),
        frame_centre_offsets,
    })
}

/// Parses and validates picture-level copyright metadata.
///
/// # Errors
///
/// Returns positional incomplete, malformed, or unsupported-extension errors.
pub fn parse_copyright_extension(
    unit: StartCodeUnit<'_>,
) -> Result<CopyrightExtension, DecodeError> {
    const CONTEXT: SyntaxContext = SyntaxContext::CopyrightExtension;
    require_start_code(unit, EXTENSION_START_CODE, CONTEXT)?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    let identifier = read_u8(&mut reader, 4, base_offset, CONTEXT)?;
    if identifier != COPYRIGHT_EXTENSION_IDENTIFIER {
        return Err(UnsupportedError {
            position: StreamPosition::byte(base_offset),
            context: CONTEXT,
            kind: UnsupportedKind::Extension { identifier },
        }
        .into());
    }

    let copyright_flag = read_bool(&mut reader, base_offset, CONTEXT)?;
    let copyright_identifier = read_u8(&mut reader, 8, base_offset, CONTEXT)?;
    let original = read_bool(&mut reader, base_offset, CONTEXT)?;
    let reserved = read_u8(&mut reader, 7, base_offset, CONTEXT)?;
    if reserved != 0 {
        return Err(malformed_reserved(
            base_offset,
            14,
            CONTEXT,
            SyntaxField::CopyrightReserved,
            u32::from(reserved),
        ));
    }
    read_marker(&mut reader, base_offset, CONTEXT)?;
    let number_1 = read_bits(&mut reader, 20, base_offset, CONTEXT)?;
    read_marker(&mut reader, base_offset, CONTEXT)?;
    let number_2 = read_bits(&mut reader, 22, base_offset, CONTEXT)?;
    read_marker(&mut reader, base_offset, CONTEXT)?;
    let number_3 = read_bits(&mut reader, 22, base_offset, CONTEXT)?;
    require_zero_tail(&mut reader, base_offset, CONTEXT)?;

    if !copyright_flag && copyright_identifier != 0 {
        return Err(MalformedError {
            position: position_from(StreamPosition::byte(base_offset), 5),
            context: CONTEXT,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::CopyrightIdentifier,
                expected: 0,
                actual: u32::from(copyright_identifier),
            },
        }
        .into());
    }
    if (!copyright_flag || copyright_identifier == 0)
        && let Some((relative_bits, actual)) = [
            (22_usize, number_1),
            (43_usize, number_2),
            (66_usize, number_3),
        ]
        .into_iter()
        .find(|(_, part)| *part != 0)
    {
        return Err(MalformedError {
            position: position_from(StreamPosition::byte(base_offset), relative_bits),
            context: CONTEXT,
            kind: MalformedKind::ForbiddenValue {
                field: SyntaxField::CopyrightNumber,
                value: actual,
            },
        }
        .into());
    }

    Ok(CopyrightExtension {
        position: StreamPosition::byte(base_offset),
        copyright_flag,
        copyright_identifier,
        original,
        copyright_number: (u64::from(number_1) << 44)
            | (u64::from(number_2) << 22)
            | u64::from(number_3),
    })
}

const fn frame_centre_offset_count(
    progressive_sequence: bool,
    coding: PictureCodingExtension,
) -> usize {
    if progressive_sequence {
        if !coding.flags.repeat_first_field() {
            1
        } else if coding.flags.top_field_first() {
            3
        } else {
            2
        }
    } else {
        match coding.picture_structure {
            PictureStructure::TopField | PictureStructure::BottomField => 1,
            PictureStructure::Frame if coding.flags.repeat_first_field() => 3,
            PictureStructure::Frame => 2,
        }
    }
}

/// Parses a picture-level quantizer-matrix extension.
///
/// All four optional matrix payloads are consumed before subset validation.
///
/// # Errors
///
/// Returns positional incomplete, malformed, or unsupported-extension errors.
pub fn parse_quant_matrix_extension(
    unit: StartCodeUnit<'_>,
) -> Result<QuantMatrixExtension, DecodeError> {
    require_start_code(
        unit,
        EXTENSION_START_CODE,
        SyntaxContext::QuantMatrixExtension,
    )?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    let identifier = read_u8(
        &mut reader,
        4,
        base_offset,
        SyntaxContext::QuantMatrixExtension,
    )?;
    if identifier != QUANT_MATRIX_EXTENSION_IDENTIFIER {
        return Err(UnsupportedError {
            position: StreamPosition::byte(base_offset),
            context: SyntaxContext::QuantMatrixExtension,
            kind: UnsupportedKind::Extension { identifier },
        }
        .into());
    }

    let intra_quantizer_matrix = read_optional_matrix(&mut reader, base_offset)?;
    let non_intra_quantizer_matrix = read_optional_matrix(&mut reader, base_offset)?;
    let chroma_intra_quantizer_matrix = read_optional_matrix(&mut reader, base_offset)?;
    let chroma_non_intra_quantizer_matrix = read_optional_matrix(&mut reader, base_offset)?;
    require_zero_tail(
        &mut reader,
        base_offset,
        SyntaxContext::QuantMatrixExtension,
    )?;

    Ok(QuantMatrixExtension {
        position: StreamPosition::byte(base_offset),
        intra_quantizer_matrix,
        non_intra_quantizer_matrix,
        chroma_intra_quantizer_matrix,
        chroma_non_intra_quantizer_matrix,
    })
}

/// Validates matrix-extension fields accepted by progressive 4:2:0 I/P/B pictures.
///
/// # Errors
///
/// Returns positional malformed errors for forbidden matrix values or 4:2:0
/// chroma-only flags. Common intra and non-intra replacements are returned in
/// coefficient raster order for persistent sequence and picture state.
pub fn validate_quant_matrix_extension_subset(
    extension: &QuantMatrixExtension,
) -> Result<QuantizerMatrixUpdates, DecodeError> {
    let mut flag_offset = 4_usize;
    let intra_quantizer_matrix = if let Some(transmitted) = extension.intra_quantizer_matrix {
        let matrix = validate_intra_matrix_download(
            &transmitted,
            position_from(extension.position, flag_offset + 1),
            SyntaxContext::QuantMatrixExtension,
        )?;
        flag_offset += 1 + 64 * 8;
        Some(matrix)
    } else {
        flag_offset += 1;
        None
    };

    let non_intra_quantizer_matrix = if let Some(transmitted) = extension.non_intra_quantizer_matrix
    {
        Some(validate_non_intra_matrix_download(
            &transmitted,
            position_from(extension.position, flag_offset + 1),
            SyntaxContext::QuantMatrixExtension,
        )?)
    } else {
        None
    };
    flag_offset += 1;

    if let Some(transmitted) = extension.chroma_intra_quantizer_matrix {
        validate_intra_matrix_download(
            &transmitted,
            position_from(extension.position, flag_offset + 1),
            SyntaxContext::QuantMatrixExtension,
        )?;
        return Err(expected_quant_matrix_flag(extension.position, flag_offset));
    }
    flag_offset += 1;

    if let Some(transmitted) = extension.chroma_non_intra_quantizer_matrix {
        validate_non_intra_matrix_download(
            &transmitted,
            position_from(extension.position, flag_offset + 1),
            SyntaxContext::QuantMatrixExtension,
        )?;
        return Err(expected_quant_matrix_flag(extension.position, flag_offset));
    }

    Ok(QuantizerMatrixUpdates {
        intra: intra_quantizer_matrix,
        non_intra: non_intra_quantizer_matrix,
    })
}

fn read_optional_matrix(
    reader: &mut BitReader<'_>,
    base_offset: u64,
) -> Result<Option<[u8; 64]>, DecodeError> {
    if read_bool(reader, base_offset, SyntaxContext::QuantMatrixExtension)? {
        read_matrix(reader, base_offset, SyntaxContext::QuantMatrixExtension).map(Some)
    } else {
        Ok(None)
    }
}

fn expected_quant_matrix_flag(position: StreamPosition, relative_bits: usize) -> DecodeError {
    MalformedError {
        position: position_from(position, relative_bits),
        context: SyntaxContext::QuantMatrixExtension,
        kind: MalformedKind::ExpectedValue {
            field: SyntaxField::QuantizerMatrix,
            expected: 0,
            actual: 1,
        },
    }
    .into()
}

fn read_picture_coding_fields(
    reader: &mut BitReader<'_>,
    base_offset: u64,
) -> Result<([[u8; 2]; 2], IntraDcPrecision, PictureStructure), DecodeError> {
    let mut f_code = [[0_u8; 2]; 2];
    for (index, value) in f_code.iter_mut().flatten().enumerate() {
        let relative_bits = 4 + index * 4;
        *value = read_u8(
            reader,
            4,
            base_offset,
            SyntaxContext::PictureCodingExtension,
        )?;
        validate_f_code(*value, base_offset, relative_bits)?;
    }
    let intra_dc_precision = match read_u8(
        reader,
        2,
        base_offset,
        SyntaxContext::PictureCodingExtension,
    )? {
        0 => IntraDcPrecision::EightBit,
        1 => IntraDcPrecision::NineBit,
        2 => IntraDcPrecision::TenBit,
        _ => IntraDcPrecision::ElevenBit,
    };
    let picture_structure = match read_u8(
        reader,
        2,
        base_offset,
        SyntaxContext::PictureCodingExtension,
    )? {
        1 => PictureStructure::TopField,
        2 => PictureStructure::BottomField,
        3 => PictureStructure::Frame,
        value => {
            return Err(malformed_reserved(
                base_offset,
                22,
                SyntaxContext::PictureCodingExtension,
                SyntaxField::PictureStructure,
                u32::from(value),
            ));
        }
    };
    Ok((f_code, intra_dc_precision, picture_structure))
}

fn read_picture_coding_flags(
    reader: &mut BitReader<'_>,
    base_offset: u64,
) -> Result<(PictureCodingFlags, Option<CompositeDisplay>), DecodeError> {
    let mut bits = 0_u16;
    for index in 0..9 {
        if read_bool(reader, base_offset, SyntaxContext::PictureCodingExtension)? {
            bits |= 1 << index;
        }
    }
    let flags = PictureCodingFlags(bits);
    let composite_display =
        if read_bool(reader, base_offset, SyntaxContext::PictureCodingExtension)? {
            Some(read_composite_display(reader, base_offset)?)
        } else {
            None
        };
    Ok((flags, composite_display))
}

fn read_composite_display(
    reader: &mut BitReader<'_>,
    base_offset: u64,
) -> Result<CompositeDisplay, DecodeError> {
    Ok(CompositeDisplay {
        v_axis: read_bool(reader, base_offset, SyntaxContext::PictureCodingExtension)?,
        field_sequence: read_u8(
            reader,
            3,
            base_offset,
            SyntaxContext::PictureCodingExtension,
        )?,
        sub_carrier: read_bool(reader, base_offset, SyntaxContext::PictureCodingExtension)?,
        burst_amplitude: read_u8(
            reader,
            7,
            base_offset,
            SyntaxContext::PictureCodingExtension,
        )?,
        sub_carrier_phase: read_u8(
            reader,
            8,
            base_offset,
            SyntaxContext::PictureCodingExtension,
        )?,
    })
}

/// Validates picture fields accepted by the Main Profile 4:2:0 frame- and
/// field-picture subset in the context of its validated sequence.
///
/// # Errors
///
/// Returns positional malformed errors for contradictory MPEG-2 signalling and
/// unsupported errors for valid features outside the supported subset.
pub fn validate_picture_subset(
    picture: &PictureHeader,
    coding: &PictureCodingExtension,
    sequence: SequenceParameters,
) -> Result<(), DecodeError> {
    match coding.picture_structure {
        PictureStructure::Frame => {
            validate_frame_picture_subset(picture, coding, sequence.progressive_sequence)?;
            validate_repeat_first_field_profile(picture, coding, sequence)
        }
        PictureStructure::TopField | PictureStructure::BottomField => {
            validate_field_picture_subset(picture, coding, sequence.progressive_sequence)
        }
    }
}

fn validate_frame_picture_subset(
    picture: &PictureHeader,
    coding: &PictureCodingExtension,
    progressive_sequence: bool,
) -> Result<(), DecodeError> {
    debug_assert_eq!(coding.picture_structure, PictureStructure::Frame);
    validate_frame_picture_flags(coding, progressive_sequence)?;
    match picture.coding_type {
        PictureCodingType::I => validate_intra_f_codes(coding)?,
        PictureCodingType::P => validate_predicted_f_codes(coding)?,
        PictureCodingType::B => validate_bidirectional_f_codes(coding)?,
    }
    Ok(())
}

fn validate_field_picture_subset(
    picture: &PictureHeader,
    coding: &PictureCodingExtension,
    progressive_sequence: bool,
) -> Result<(), DecodeError> {
    debug_assert_ne!(coding.picture_structure, PictureStructure::Frame);
    if progressive_sequence {
        return Err(expected_value_error(
            position_from(coding.position, 22),
            SyntaxContext::PictureSubset,
            SyntaxField::PictureStructure,
            picture_structure_value(PictureStructure::Frame),
            picture_structure_value(coding.picture_structure),
        ));
    }
    validate_field_picture_flags(coding)?;
    match picture.coding_type {
        PictureCodingType::I => validate_intra_f_codes(coding),
        PictureCodingType::P => validate_predicted_f_codes(coding),
        PictureCodingType::B => validate_bidirectional_f_codes(coding),
    }
}

fn validate_field_picture_flags(coding: &PictureCodingExtension) -> Result<(), DecodeError> {
    for (relative_bits, field, actual) in [
        (
            24,
            SyntaxField::TopFieldFirst,
            coding.flags.top_field_first(),
        ),
        (
            25,
            SyntaxField::FramePredFrameDct,
            coding.flags.frame_pred_frame_dct(),
        ),
        (
            30,
            SyntaxField::RepeatFirstField,
            coding.flags.repeat_first_field(),
        ),
        (
            31,
            SyntaxField::Chroma420Type,
            coding.flags.chroma_420_type(),
        ),
        (
            32,
            SyntaxField::ProgressiveFrame,
            coding.flags.progressive_frame(),
        ),
    ] {
        if actual {
            return Err(expected_value_error(
                position_from(coding.position, relative_bits),
                SyntaxContext::PictureSubset,
                field,
                0,
                1,
            ));
        }
    }
    Ok(())
}

fn validate_repeat_first_field_profile(
    picture: &PictureHeader,
    coding: &PictureCodingExtension,
    sequence: SequenceParameters,
) -> Result<(), DecodeError> {
    if !coding.flags.repeat_first_field() {
        return Ok(());
    }
    let allowed_by_rate = if sequence.progressive_sequence {
        matches!(sequence.frame_rate, FrameRate::Fps59_94 | FrameRate::Fps60)
    } else {
        !matches!(sequence.frame_rate, FrameRate::Fps23_976 | FrameRate::Fps24)
    };
    let b_picture_allowed = picture.coding_type != PictureCodingType::B
        || (sequence.height <= 480 && sequence.frame_rate != FrameRate::Fps25);
    if allowed_by_rate && b_picture_allowed {
        return Ok(());
    }
    Err(expected_value_error(
        position_from(coding.position, 30),
        SyntaxContext::PictureSubset,
        SyntaxField::RepeatFirstField,
        0,
        1,
    ))
}

/// Parses slice fields through the terminating `extra_bit_slice` zero.
///
/// Macroblock data is deliberately left unread. `vertical_size` controls the
/// large-picture vertical-position extension defined by H.262.
///
/// # Errors
///
/// Returns positional incomplete or malformed syntax errors.
pub fn parse_slice_header(
    unit: StartCodeUnit<'_>,
    vertical_size: u16,
) -> Result<SliceHeader, DecodeError> {
    if !(0x01..=0xaf).contains(&unit.start_code.code) {
        return Err(MalformedError {
            position: StreamPosition::byte(unit.start_code.prefix_offset.saturating_add(3)),
            context: SyntaxContext::SliceHeader,
            kind: MalformedKind::UnexpectedStartCode {
                expected: 0x01,
                actual: unit.start_code.code,
            },
        }
        .into());
    }
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    let vertical_extension = if vertical_size > 2_800 {
        Some(read_u8(
            &mut reader,
            3,
            base_offset,
            SyntaxContext::SliceHeader,
        )?)
    } else {
        None
    };
    if vertical_extension.is_some() && unit.start_code.code > 0x80 {
        return Err(malformed_reserved(
            unit.start_code.prefix_offset.saturating_add(3),
            0,
            SyntaxContext::SliceHeader,
            SyntaxField::VerticalSizeValue,
            u32::from(unit.start_code.code),
        ));
    }
    let quantizer_scale_code = read_u8(&mut reader, 5, base_offset, SyntaxContext::SliceHeader)?;
    if quantizer_scale_code == 0 {
        return Err(malformed_zero(
            base_offset,
            usize::from(vertical_extension.is_some()) * 3,
            SyntaxContext::SliceHeader,
            SyntaxField::QuantizerScaleCode,
        ));
    }

    let mut intra_slice = false;
    let mut slice_picture_id = None;
    let mut extra_information_bytes = 0_usize;
    if read_bool(&mut reader, base_offset, SyntaxContext::SliceHeader)? {
        intra_slice = read_bool(&mut reader, base_offset, SyntaxContext::SliceHeader)?;
        let picture_id_enable = read_bool(&mut reader, base_offset, SyntaxContext::SliceHeader)?;
        let picture_id = read_u8(&mut reader, 6, base_offset, SyntaxContext::SliceHeader)?;
        if picture_id_enable {
            slice_picture_id = Some(picture_id);
        } else if picture_id != 0 {
            return Err(expected_value_error(
                position_from(StreamPosition::byte(base_offset), reader.position() - 6),
                SyntaxContext::SliceHeader,
                SyntaxField::SlicePictureId,
                0,
                u32::from(picture_id),
            ));
        }
        extra_information_bytes =
            read_extra_information(&mut reader, base_offset, SyntaxContext::SliceHeader)?;
    }
    if reader.is_empty() {
        return Err(crate::IncompleteError {
            position: StreamPosition::from_relative_bits(base_offset, reader.position()),
            context: SyntaxContext::SliceHeader,
            needed_bits: 1,
            remaining_bits: 0,
        }
        .into());
    }

    let vertical_position = match vertical_extension {
        Some(extension) => (u16::from(extension) << 7) + u16::from(unit.start_code.code),
        None => u16::from(unit.start_code.code),
    };
    Ok(SliceHeader {
        position: StreamPosition::byte(base_offset),
        macroblock_row: vertical_position - 1,
        quantizer_scale_code,
        intra_slice,
        slice_picture_id,
        extra_information_bytes,
        macroblock_bit_offset: reader.position(),
    })
}

fn validate_frame_picture_flags(
    coding: &PictureCodingExtension,
    progressive_sequence: bool,
) -> Result<(), DecodeError> {
    if progressive_sequence && coding.flags.top_field_first() && !coding.flags.repeat_first_field()
    {
        return Err(expected_value_error(
            position_from(coding.position, 24),
            SyntaxContext::PictureSubset,
            SyntaxField::TopFieldFirst,
            0,
            1,
        ));
    }
    if progressive_sequence && !coding.flags.frame_pred_frame_dct() {
        return Err(expected_value_error(
            position_from(coding.position, 25),
            SyntaxContext::PictureSubset,
            SyntaxField::FramePredFrameDct,
            1,
            0,
        ));
    }
    if progressive_sequence && !coding.flags.progressive_frame() {
        return Err(unsupported_picture_value(
            position_from(coding.position, 32),
            SyntaxField::ProgressiveFrame,
            0,
        ));
    }
    if coding.flags.chroma_420_type() != coding.flags.progressive_frame() {
        return Err(expected_value_error(
            position_from(coding.position, 31),
            SyntaxContext::PictureSubset,
            SyntaxField::Chroma420Type,
            u32::from(coding.flags.progressive_frame()),
            u32::from(coding.flags.chroma_420_type()),
        ));
    }
    if !coding.flags.progressive_frame() && coding.flags.repeat_first_field() {
        return Err(expected_value_error(
            position_from(coding.position, 30),
            SyntaxContext::PictureSubset,
            SyntaxField::RepeatFirstField,
            0,
            1,
        ));
    }
    Ok(())
}

fn validate_intra_f_codes(coding: &PictureCodingExtension) -> Result<(), DecodeError> {
    if coding.flags.concealment_motion_vectors() {
        validate_main_level_f_code_axis(coding, 0, 0, coding.f_code[0][0], 8)?;
        validate_main_level_f_code_axis(coding, 0, 1, coding.f_code[0][1], 5)?;
        for (axis, value) in coding.f_code[1].iter().enumerate() {
            if *value != 15 {
                return Err(expected_value_error(
                    position_from(coding.position, 12 + axis * 4),
                    SyntaxContext::PictureSubset,
                    SyntaxField::FCode,
                    15,
                    u32::from(*value),
                ));
            }
        }
        return Ok(());
    }

    for (index, value) in coding.f_code.iter().flatten().enumerate() {
        if *value != 15 {
            return Err(expected_value_error(
                position_from(coding.position, 4 + index * 4),
                SyntaxContext::PictureSubset,
                SyntaxField::FCode,
                15,
                u32::from(*value),
            ));
        }
    }
    Ok(())
}

fn validate_predicted_f_codes(coding: &PictureCodingExtension) -> Result<(), DecodeError> {
    if coding.f_code[0] != [15, 15] {
        validate_main_level_f_code_axis(coding, 0, 0, coding.f_code[0][0], 8)?;
        validate_main_level_f_code_axis(coding, 0, 1, coding.f_code[0][1], 5)?;
    }
    for (axis, value) in coding.f_code[1].iter().enumerate() {
        if *value != 15 {
            return Err(expected_value_error(
                position_from(coding.position, 12 + axis * 4),
                SyntaxContext::PictureSubset,
                SyntaxField::FCode,
                15,
                u32::from(*value),
            ));
        }
    }
    Ok(())
}

fn validate_bidirectional_f_codes(coding: &PictureCodingExtension) -> Result<(), DecodeError> {
    // H.262 (02/2000), Annex E Table E.8 limits Main Level frame-vector
    // horizontal f_code values to eight and vertical values to five. A pair of
    // 15 values denotes a direction that is unused throughout the picture.
    for (direction, values) in coding.f_code.iter().enumerate() {
        if *values == [15, 15] {
            continue;
        }
        validate_main_level_f_code_axis(coding, direction, 0, values[0], 8)?;
        validate_main_level_f_code_axis(coding, direction, 1, values[1], 5)?;
    }
    Ok(())
}

fn validate_main_level_f_code_axis(
    coding: &PictureCodingExtension,
    direction: usize,
    axis: usize,
    value: u8,
    maximum: u8,
) -> Result<(), DecodeError> {
    if (1..=maximum).contains(&value) {
        return Ok(());
    }
    Err(MalformedError {
        position: position_from(coding.position, 4 + direction * 8 + axis * 4),
        context: SyntaxContext::PictureSubset,
        kind: MalformedKind::ValueOutOfRange {
            field: SyntaxField::FCode,
            minimum: 1,
            maximum: u32::from(maximum),
            actual: u32::from(value),
        },
    }
    .into())
}

fn read_legacy_vector_code(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    relative_bits: usize,
    field: SyntaxField,
) -> Result<(), DecodeError> {
    let full_pel = read_bool(reader, base_offset, SyntaxContext::PictureHeader)?;
    let f_code = read_u8(reader, 3, base_offset, SyntaxContext::PictureHeader)?;
    if full_pel || f_code != 7 {
        let actual = (u32::from(full_pel) << 3) | u32::from(f_code);
        return Err(expected_value_error(
            StreamPosition::from_relative_bits(base_offset, relative_bits),
            SyntaxContext::PictureHeader,
            field,
            7,
            actual,
        ));
    }
    Ok(())
}

fn read_extra_information(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<usize, DecodeError> {
    let mut count = 0_usize;
    while read_bool(reader, base_offset, context)? {
        read_bits(reader, 8, base_offset, context)?;
        count = count.saturating_add(1);
    }
    Ok(count)
}

fn validate_f_code(value: u8, base_offset: u64, relative_bits: usize) -> Result<(), DecodeError> {
    if matches!(value, 1..=9 | 15) {
        Ok(())
    } else {
        Err(malformed_reserved(
            base_offset,
            relative_bits,
            SyntaxContext::PictureCodingExtension,
            SyntaxField::FCode,
            u32::from(value),
        ))
    }
}

fn validate_range(
    value: u8,
    maximum: u8,
    base_offset: u64,
    relative_bits: usize,
    context: SyntaxContext,
    field: SyntaxField,
) -> Result<(), DecodeError> {
    if value <= maximum {
        Ok(())
    } else {
        Err(malformed_reserved(
            base_offset,
            relative_bits,
            context,
            field,
            u32::from(value),
        ))
    }
}

fn expected_value_error(
    position: StreamPosition,
    context: SyntaxContext,
    field: SyntaxField,
    expected: u32,
    actual: u32,
) -> DecodeError {
    MalformedError {
        position,
        context,
        kind: MalformedKind::ExpectedValue {
            field,
            expected,
            actual,
        },
    }
    .into()
}

fn unsupported_picture_value(
    position: StreamPosition,
    field: SyntaxField,
    value: u32,
) -> DecodeError {
    UnsupportedError {
        position,
        context: SyntaxContext::PictureSubset,
        kind: UnsupportedKind::PictureValue { field, value },
    }
    .into()
}

const fn picture_structure_value(picture_structure: PictureStructure) -> u32 {
    match picture_structure {
        PictureStructure::TopField => 1,
        PictureStructure::BottomField => 2,
        PictureStructure::Frame => 3,
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        AspectRatio, DecodeError, FrameRate, IntraDcPrecision, IntraQuantizerMatrix,
        MalformedError, MalformedKind, NonIntraQuantizerMatrix, PictureCodingType,
        PictureStructure, SequenceParameters, StreamPosition, SyntaxContext, SyntaxField,
    };

    use super::{
        PictureCodingExtension, PictureCodingFlags, PictureHeader,
        validate_repeat_first_field_profile,
    };

    fn sequence(
        progressive_sequence: bool,
        frame_rate: FrameRate,
        height: u16,
    ) -> SequenceParameters {
        SequenceParameters {
            position: StreamPosition::byte(0),
            width: 16,
            height,
            bit_rate_value: 1,
            vbv_buffer_size_value: 1,
            intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
            non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
            aspect_ratio: AspectRatio::Ratio4By3,
            progressive_sequence,
            frame_rate,
            frame_rate_extension_n: 0,
            frame_rate_extension_d: 0,
            low_delay: false,
        }
    }

    fn picture(coding_type: PictureCodingType) -> PictureHeader {
        PictureHeader {
            position: StreamPosition::byte(0),
            temporal_reference: 0,
            coding_type,
            vbv_delay: 0xffff,
            extra_information_bytes: 0,
        }
    }

    fn repeated_progressive_frame() -> PictureCodingExtension {
        PictureCodingExtension {
            position: StreamPosition::byte(40),
            f_code: [[1; 2]; 2],
            intra_dc_precision: IntraDcPrecision::EightBit,
            picture_structure: PictureStructure::Frame,
            flags: PictureCodingFlags::from_test_bits((1 << 1) | (1 << 6) | (1 << 7) | (1 << 8)),
            composite_display: None,
        }
    }

    fn repeat_first_field_error() -> DecodeError {
        DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 43,
                bit_offset: 6,
            },
            context: SyntaxContext::PictureSubset,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::RepeatFirstField,
                expected: 0,
                actual: 1,
            },
        })
    }

    #[test]
    fn enforces_main_profile_repeat_first_field_rate_table() {
        let coding = repeated_progressive_frame();
        assert_eq!(
            validate_repeat_first_field_profile(
                &picture(PictureCodingType::I),
                &coding,
                sequence(false, FrameRate::Fps24, 480),
            ),
            Err(repeat_first_field_error())
        );
        assert_eq!(
            validate_repeat_first_field_profile(
                &picture(PictureCodingType::I),
                &coding,
                sequence(false, FrameRate::Fps25, 576),
            ),
            Ok(())
        );
        assert_eq!(
            validate_repeat_first_field_profile(
                &picture(PictureCodingType::I),
                &coding,
                sequence(true, FrameRate::Fps29_97, 480),
            ),
            Err(repeat_first_field_error())
        );
        assert_eq!(
            validate_repeat_first_field_profile(
                &picture(PictureCodingType::I),
                &coding,
                sequence(true, FrameRate::Fps59_94, 480),
            ),
            Ok(())
        );
    }

    #[test]
    fn forbids_repeated_b_picture_at_25_hz_or_above_480_lines() {
        let coding = repeated_progressive_frame();
        for sequence in [
            sequence(false, FrameRate::Fps25, 480),
            sequence(false, FrameRate::Fps29_97, 576),
        ] {
            assert_eq!(
                validate_repeat_first_field_profile(
                    &picture(PictureCodingType::B),
                    &coding,
                    sequence,
                ),
                Err(repeat_first_field_error())
            );
        }
        assert_eq!(
            validate_repeat_first_field_profile(
                &picture(PictureCodingType::B),
                &coding,
                sequence(false, FrameRate::Fps29_97, 480),
            ),
            Ok(())
        );
    }
}
