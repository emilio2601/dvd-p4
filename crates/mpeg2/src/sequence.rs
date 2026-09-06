//! MPEG-2 sequence syntax from ITU-T H.262 (02/2000), clauses 6.2.2.1,
//! 6.2.2.3, 6.2.2.4, 6.3.3, 6.3.5, 6.3.6, and 8.

use crate::{
    BitReader, BitReaderError, DecodeError, DecodeLimits, IncompleteError, LimitError, LimitKind,
    MalformedError, MalformedKind, StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField,
    UnsupportedError, UnsupportedKind,
};

const SEQUENCE_HEADER_CODE: u8 = 0xb3;
const EXTENSION_START_CODE: u8 = 0xb5;
const SEQUENCE_EXTENSION_IDENTIFIER: u8 = 1;
const SEQUENCE_DISPLAY_EXTENSION_IDENTIFIER: u8 = 2;
const MAIN_PROFILE_MAIN_LEVEL: u8 = 0x48;
const MPML_MAX_WIDTH: u16 = 720;
const MPML_MAX_HEIGHT: u16 = 576;
const MPML_MAX_FRAME_RATE: u32 = 30;
const MPML_MAX_LUMA_SAMPLE_RATE: u64 = 10_368_000;
const MPML_MAX_BIT_RATE_VALUE: u32 = 15_000_000 / 400;
const MPML_MAX_VBV_BUFFER_SIZE_VALUE: u32 = 1_835_008 / (16 * 1_024);
const MATRIX_VALUE_COUNT: usize = 64;
const INTRA_MATRIX_DATA_OFFSET_BITS: usize = 63;
const ZIGZAG_TO_RASTER: [usize; MATRIX_VALUE_COUNT] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Validated intra weighting matrix in row-major 8-by-8 raster order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntraQuantizerMatrix {
    weights: [u8; MATRIX_VALUE_COUNT],
}

impl IntraQuantizerMatrix {
    /// Default intra weighting matrix from H.262 clause 6.3.11.
    pub const DEFAULT: Self = Self {
        weights: [
            8, 16, 19, 22, 26, 27, 29, 34, 16, 16, 22, 24, 27, 29, 34, 37, 19, 22, 26, 27, 29, 34,
            34, 38, 22, 22, 26, 27, 29, 34, 37, 40, 22, 26, 27, 29, 32, 35, 40, 48, 26, 27, 29, 32,
            35, 40, 48, 58, 26, 27, 29, 34, 38, 46, 56, 69, 27, 29, 35, 38, 46, 56, 69, 83,
        ],
    };

    /// Creates a matrix from row-major weights after checking H.262 constraints.
    ///
    /// # Errors
    ///
    /// Returns the offending raster index and value when the DC weight is not
    /// eight or any weight is zero.
    pub const fn from_raster_order(
        weights: [u8; MATRIX_VALUE_COUNT],
    ) -> Result<Self, IntraQuantizerMatrixError> {
        if weights[0] != 8 {
            return Err(IntraQuantizerMatrixError {
                raster_index: 0,
                value: weights[0],
            });
        }
        let mut index = 0;
        while index < MATRIX_VALUE_COUNT {
            if weights[index] == 0 {
                return Err(IntraQuantizerMatrixError {
                    raster_index: index,
                    value: 0,
                });
            }
            index += 1;
        }
        Ok(Self { weights })
    }

    /// Returns the weights in the same raster order as decoded coefficients.
    #[must_use]
    pub const fn raster_order(&self) -> &[u8; MATRIX_VALUE_COUNT] {
        &self.weights
    }
}

/// Invalid caller-supplied intra weighting matrix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntraQuantizerMatrixError {
    /// Row-major coefficient index containing the invalid weight.
    pub raster_index: usize,
    /// Invalid weight at `raster_index`.
    pub value: u8,
}

/// Validated non-intra weighting matrix in row-major 8-by-8 raster order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NonIntraQuantizerMatrix {
    weights: [u8; MATRIX_VALUE_COUNT],
}

impl NonIntraQuantizerMatrix {
    /// Default non-intra weighting matrix from H.262 clause 6.3.11.
    pub const DEFAULT: Self = Self {
        weights: [16; MATRIX_VALUE_COUNT],
    };

    /// Creates a matrix from row-major non-zero weights.
    ///
    /// # Errors
    ///
    /// Returns the offending raster index when a weight is zero.
    pub const fn from_raster_order(
        weights: [u8; MATRIX_VALUE_COUNT],
    ) -> Result<Self, NonIntraQuantizerMatrixError> {
        let mut index = 0;
        while index < MATRIX_VALUE_COUNT {
            if weights[index] == 0 {
                return Err(NonIntraQuantizerMatrixError {
                    raster_index: index,
                });
            }
            index += 1;
        }
        Ok(Self { weights })
    }

    /// Returns the weights in the same raster order as decoded coefficients.
    #[must_use]
    pub const fn raster_order(&self) -> &[u8; MATRIX_VALUE_COUNT] {
        &self.weights
    }
}

/// Invalid caller-supplied non-intra weighting matrix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NonIntraQuantizerMatrixError {
    /// Row-major coefficient index containing a zero weight.
    pub raster_index: usize,
}

/// Display aspect ratio signalled by a sequence header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AspectRatio {
    /// Square samples.
    Square,
    /// 4:3 display aspect ratio.
    Ratio4By3,
    /// 16:9 display aspect ratio.
    Ratio16By9,
    /// 2.21:1 display aspect ratio.
    Ratio221By1,
}

/// Base frame-rate code signalled by a sequence header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameRate {
    /// 24 000 / 1001 frames per second.
    Fps23_976,
    /// 24 frames per second.
    Fps24,
    /// 25 frames per second.
    Fps25,
    /// 30 000 / 1001 frames per second.
    Fps29_97,
    /// 30 frames per second.
    Fps30,
    /// 50 frames per second.
    Fps50,
    /// 60 000 / 1001 frames per second.
    Fps59_94,
    /// 60 frames per second.
    Fps60,
}

impl FrameRate {
    /// Base frame rate as an exact numerator and denominator.
    #[must_use]
    pub const fn ratio(self) -> (u32, u32) {
        match self {
            Self::Fps23_976 => (24_000, 1_001),
            Self::Fps24 => (24, 1),
            Self::Fps25 => (25, 1),
            Self::Fps29_97 => (30_000, 1_001),
            Self::Fps30 => (30, 1),
            Self::Fps50 => (50, 1),
            Self::Fps59_94 => (60_000, 1_001),
            Self::Fps60 => (60, 1),
        }
    }
}

/// Chroma sampling format signalled by a sequence extension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChromaFormat {
    /// 4:2:0 chroma sampling.
    Chroma420,
    /// 4:2:2 chroma sampling.
    Chroma422,
    /// 4:4:4 chroma sampling.
    Chroma444,
}

/// Parsed sequence-header payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SequenceHeader {
    /// Absolute position of `horizontal_size_value`.
    pub position: StreamPosition,
    /// Twelve least-significant horizontal-size bits.
    pub horizontal_size_value: u16,
    /// Twelve least-significant vertical-size bits.
    pub vertical_size_value: u16,
    /// Display aspect ratio.
    pub aspect_ratio: AspectRatio,
    /// Base frame rate.
    pub frame_rate: FrameRate,
    /// Eighteen least-significant bit-rate bits.
    pub bit_rate_value: u32,
    /// Ten least-significant VBV-buffer-size bits.
    pub vbv_buffer_size_value: u16,
    /// MPEG-1 constrained-parameters flag.
    pub constrained_parameters: bool,
    /// Optional custom intra quantizer matrix in transmitted order.
    pub intra_quantizer_matrix: Option<[u8; 64]>,
    /// Optional custom non-intra quantizer matrix in transmitted order.
    pub non_intra_quantizer_matrix: Option<[u8; 64]>,
}

/// Parsed MPEG-2 sequence-extension payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SequenceExtension {
    /// Absolute position of `extension_start_code_identifier`.
    pub position: StreamPosition,
    /// Raw profile and level indication.
    pub profile_and_level_indication: u8,
    /// Whether every picture in the sequence is progressive.
    pub progressive_sequence: bool,
    /// Chroma sampling format.
    pub chroma_format: ChromaFormat,
    /// Two most-significant horizontal-size bits.
    pub horizontal_size_extension: u8,
    /// Two most-significant vertical-size bits.
    pub vertical_size_extension: u8,
    /// Twelve most-significant bit-rate bits.
    pub bit_rate_extension: u16,
    /// Eight most-significant VBV-buffer-size bits.
    pub vbv_buffer_size_extension: u8,
    /// Low-delay sequence flag.
    pub low_delay: bool,
    /// Frame-rate numerator extension.
    pub frame_rate_extension_n: u8,
    /// Frame-rate denominator extension.
    pub frame_rate_extension_d: u8,
}

/// Source video representation signalled by a sequence-display extension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SequenceVideoFormat {
    /// Component video.
    Component,
    /// PAL source representation.
    Pal,
    /// NTSC source representation.
    Ntsc,
    /// SECAM source representation.
    Secam,
    /// MAC source representation.
    Mac,
    /// Source representation is unspecified.
    Unspecified,
}

/// Source colour primaries from H.262 Table 6-7.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColourPrimaries {
    /// Recommendation ITU-R BT.709.
    Bt709,
    /// Source primaries are unspecified.
    Unspecified,
    /// Recommendation ITU-R BT.470-2 System M.
    Bt470SystemM,
    /// Recommendation ITU-R BT.470-2 Systems B and G.
    Bt470SystemsBg,
    /// SMPTE 170M.
    Smpte170M,
    /// SMPTE 240M (1987).
    Smpte240M,
}

/// Source transfer characteristic from H.262 Table 6-8.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferCharacteristics {
    /// Recommendation ITU-R BT.709.
    Bt709,
    /// Source transfer characteristic is unspecified.
    Unspecified,
    /// Recommendation ITU-R BT.470-2 System M.
    Bt470SystemM,
    /// Recommendation ITU-R BT.470-2 Systems B and G.
    Bt470SystemsBg,
    /// SMPTE 170M.
    Smpte170M,
    /// SMPTE 240M (1987).
    Smpte240M,
    /// Linear transfer characteristic.
    Linear,
}

/// Luma/chroma matrix coefficients from H.262 Table 6-9.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MatrixCoefficients {
    /// Recommendation ITU-R BT.709.
    Bt709,
    /// Matrix coefficients are unspecified.
    Unspecified,
    /// FCC matrix coefficients.
    Fcc,
    /// Recommendation ITU-R BT.470-2 Systems B and G.
    Bt470SystemsBg,
    /// SMPTE 170M.
    Smpte170M,
    /// SMPTE 240M (1987).
    Smpte240M,
}

/// Explicit source colour-description fields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ColourDescription {
    /// Source chromaticity coordinates.
    pub primaries: ColourPrimaries,
    /// Source opto-electronic transfer characteristic.
    pub transfer_characteristics: TransferCharacteristics,
    /// Matrix used to derive luminance and chrominance signals.
    pub matrix_coefficients: MatrixCoefficients,
}

/// Position-independent display metadata associated with a sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SequenceDisplay {
    /// Representation of the pictures before MPEG-2 coding.
    pub video_format: SequenceVideoFormat,
    /// Explicit colour description, when present.
    pub colour_description: Option<ColourDescription>,
    /// Width of the intended display active region, in luma samples.
    pub display_horizontal_size: u16,
    /// Height of the intended display active region, in lines.
    pub display_vertical_size: u16,
}

/// Parsed MPEG-2 sequence-display-extension payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SequenceDisplayExtension {
    /// Absolute position of `extension_start_code_identifier`.
    pub position: StreamPosition,
    /// Display metadata carried by the extension.
    pub display: SequenceDisplay,
}

/// Combined sequence values accepted by the decoder subset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SequenceParameters {
    /// Absolute position of the sequence dimensions.
    pub position: StreamPosition,
    /// Combined fourteen-bit horizontal size.
    pub width: u16,
    /// Combined fourteen-bit vertical size.
    pub height: u16,
    /// Combined thirty-bit bit-rate value.
    pub bit_rate_value: u32,
    /// Combined eighteen-bit VBV-buffer-size value.
    pub vbv_buffer_size_value: u32,
    /// Validated intra weighting matrix in coefficient raster order.
    pub intra_quantizer_matrix: IntraQuantizerMatrix,
    /// Validated non-intra weighting matrix in coefficient raster order.
    pub non_intra_quantizer_matrix: NonIntraQuantizerMatrix,
    /// Display aspect ratio.
    pub aspect_ratio: AspectRatio,
    /// Whether every picture in the sequence is progressive.
    pub progressive_sequence: bool,
    /// Base frame rate before extension scaling.
    pub frame_rate: FrameRate,
    /// Frame-rate numerator extension.
    pub frame_rate_extension_n: u8,
    /// Frame-rate denominator extension.
    pub frame_rate_extension_d: u8,
    /// Low-delay sequence flag.
    pub low_delay: bool,
}

/// Parses a sequence-header start-code unit.
///
/// Custom quantizer matrices are consumed and returned. They are rejected only
/// by [`validate_sequence_subset`], after the complete header is available.
///
/// # Errors
///
/// Returns a positional [`DecodeError::Incomplete`] or
/// [`DecodeError::Malformed`] for truncated or invalid syntax.
pub fn parse_sequence_header(unit: StartCodeUnit<'_>) -> Result<SequenceHeader, DecodeError> {
    require_start_code(unit, SEQUENCE_HEADER_CODE, SyntaxContext::SequenceHeader)?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);

    let horizontal_size_value =
        read_u16(&mut reader, 12, base_offset, SyntaxContext::SequenceHeader)?;
    if horizontal_size_value == 0 {
        return Err(malformed_zero(
            base_offset,
            0,
            SyntaxContext::SequenceHeader,
            SyntaxField::HorizontalSizeValue,
        ));
    }

    let vertical_size_value =
        read_u16(&mut reader, 12, base_offset, SyntaxContext::SequenceHeader)?;
    if vertical_size_value == 0 {
        return Err(malformed_zero(
            base_offset,
            12,
            SyntaxContext::SequenceHeader,
            SyntaxField::VerticalSizeValue,
        ));
    }

    let aspect_value = read_u8(&mut reader, 4, base_offset, SyntaxContext::SequenceHeader)?;
    let aspect_ratio = match aspect_value {
        1 => AspectRatio::Square,
        2 => AspectRatio::Ratio4By3,
        3 => AspectRatio::Ratio16By9,
        4 => AspectRatio::Ratio221By1,
        value => {
            return Err(malformed_reserved(
                base_offset,
                24,
                SyntaxContext::SequenceHeader,
                SyntaxField::AspectRatioInformation,
                u32::from(value),
            ));
        }
    };

    let frame_rate_value = read_u8(&mut reader, 4, base_offset, SyntaxContext::SequenceHeader)?;
    let frame_rate = match frame_rate_value {
        1 => FrameRate::Fps23_976,
        2 => FrameRate::Fps24,
        3 => FrameRate::Fps25,
        4 => FrameRate::Fps29_97,
        5 => FrameRate::Fps30,
        6 => FrameRate::Fps50,
        7 => FrameRate::Fps59_94,
        8 => FrameRate::Fps60,
        value => {
            return Err(malformed_reserved(
                base_offset,
                28,
                SyntaxContext::SequenceHeader,
                SyntaxField::FrameRateCode,
                u32::from(value),
            ));
        }
    };

    let bit_rate_value = read_bits(&mut reader, 18, base_offset, SyntaxContext::SequenceHeader)?;
    read_marker(&mut reader, base_offset, SyntaxContext::SequenceHeader)?;
    let vbv_buffer_size_value =
        read_u16(&mut reader, 10, base_offset, SyntaxContext::SequenceHeader)?;
    let constrained_parameters =
        read_bool(&mut reader, base_offset, SyntaxContext::SequenceHeader)?;

    let intra_quantizer_matrix =
        if read_bool(&mut reader, base_offset, SyntaxContext::SequenceHeader)? {
            Some(read_matrix(
                &mut reader,
                base_offset,
                SyntaxContext::SequenceHeader,
            )?)
        } else {
            None
        };

    let non_intra_quantizer_matrix =
        if read_bool(&mut reader, base_offset, SyntaxContext::SequenceHeader)? {
            Some(read_matrix(
                &mut reader,
                base_offset,
                SyntaxContext::SequenceHeader,
            )?)
        } else {
            None
        };
    require_zero_tail(&mut reader, base_offset, SyntaxContext::SequenceHeader)?;

    Ok(SequenceHeader {
        position: StreamPosition::byte(base_offset),
        horizontal_size_value,
        vertical_size_value,
        aspect_ratio,
        frame_rate,
        bit_rate_value,
        vbv_buffer_size_value,
        constrained_parameters,
        intra_quantizer_matrix,
        non_intra_quantizer_matrix,
    })
}

/// Parses a sequence-extension start-code unit.
///
/// # Errors
///
/// Returns a positional [`DecodeError::Incomplete`] or
/// [`DecodeError::Malformed`] for truncated or invalid syntax, and
/// [`DecodeError::Unsupported`] when the unit contains another extension.
pub fn parse_sequence_extension(unit: StartCodeUnit<'_>) -> Result<SequenceExtension, DecodeError> {
    require_start_code(unit, EXTENSION_START_CODE, SyntaxContext::SequenceExtension)?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);

    let identifier = read_u8(
        &mut reader,
        4,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    if identifier != SEQUENCE_EXTENSION_IDENTIFIER {
        return Err(UnsupportedError {
            position: StreamPosition::byte(base_offset),
            context: SyntaxContext::SequenceExtension,
            kind: UnsupportedKind::Extension { identifier },
        }
        .into());
    }

    let profile_and_level_indication = read_u8(
        &mut reader,
        8,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    let progressive_sequence =
        read_bool(&mut reader, base_offset, SyntaxContext::SequenceExtension)?;
    let chroma_value = read_u8(
        &mut reader,
        2,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    let chroma_format = match chroma_value {
        1 => ChromaFormat::Chroma420,
        2 => ChromaFormat::Chroma422,
        3 => ChromaFormat::Chroma444,
        value => {
            return Err(malformed_reserved(
                base_offset,
                13,
                SyntaxContext::SequenceExtension,
                SyntaxField::ChromaFormat,
                u32::from(value),
            ));
        }
    };

    let horizontal_size_extension = read_u8(
        &mut reader,
        2,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    let vertical_size_extension = read_u8(
        &mut reader,
        2,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    let bit_rate_extension = read_u16(
        &mut reader,
        12,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    read_marker(&mut reader, base_offset, SyntaxContext::SequenceExtension)?;
    let vbv_buffer_size_extension = read_u8(
        &mut reader,
        8,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    let low_delay = read_bool(&mut reader, base_offset, SyntaxContext::SequenceExtension)?;
    let frame_rate_extension_n = read_u8(
        &mut reader,
        2,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    let frame_rate_extension_d = read_u8(
        &mut reader,
        5,
        base_offset,
        SyntaxContext::SequenceExtension,
    )?;
    require_zero_tail(&mut reader, base_offset, SyntaxContext::SequenceExtension)?;

    Ok(SequenceExtension {
        position: StreamPosition::byte(base_offset),
        profile_and_level_indication,
        progressive_sequence,
        chroma_format,
        horizontal_size_extension,
        vertical_size_extension,
        bit_rate_extension,
        vbv_buffer_size_extension,
        low_delay,
        frame_rate_extension_n,
        frame_rate_extension_d,
    })
}

/// Parses and validates a sequence-display-extension start-code unit.
///
/// # Errors
///
/// Returns a positional [`DecodeError::Incomplete`] or
/// [`DecodeError::Malformed`] for truncated, forbidden, or reserved syntax,
/// and [`DecodeError::Unsupported`] when the unit contains another extension.
pub fn parse_sequence_display_extension(
    unit: StartCodeUnit<'_>,
) -> Result<SequenceDisplayExtension, DecodeError> {
    const CONTEXT: SyntaxContext = SyntaxContext::SequenceDisplayExtension;

    require_start_code(unit, EXTENSION_START_CODE, CONTEXT)?;
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);

    let identifier = read_u8(&mut reader, 4, base_offset, CONTEXT)?;
    if identifier != SEQUENCE_DISPLAY_EXTENSION_IDENTIFIER {
        return Err(UnsupportedError {
            position: StreamPosition::byte(base_offset),
            context: CONTEXT,
            kind: UnsupportedKind::Extension { identifier },
        }
        .into());
    }

    let video_format_value = read_u8(&mut reader, 3, base_offset, CONTEXT)?;
    let video_format = match video_format_value {
        0 => SequenceVideoFormat::Component,
        1 => SequenceVideoFormat::Pal,
        2 => SequenceVideoFormat::Ntsc,
        3 => SequenceVideoFormat::Secam,
        4 => SequenceVideoFormat::Mac,
        5 => SequenceVideoFormat::Unspecified,
        value => {
            return Err(malformed_reserved(
                base_offset,
                4,
                CONTEXT,
                SyntaxField::VideoFormat,
                u32::from(value),
            ));
        }
    };

    let colour_description = read_colour_description(&mut reader, base_offset, CONTEXT)?;

    let display_horizontal_size = read_u16(&mut reader, 14, base_offset, CONTEXT)?;
    read_marker(&mut reader, base_offset, CONTEXT)?;
    let display_vertical_size = read_u16(&mut reader, 14, base_offset, CONTEXT)?;
    require_zero_tail(&mut reader, base_offset, CONTEXT)?;

    Ok(SequenceDisplayExtension {
        position: StreamPosition::byte(base_offset),
        display: SequenceDisplay {
            video_format,
            colour_description,
            display_horizontal_size,
            display_vertical_size,
        },
    })
}

fn read_colour_description(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<Option<ColourDescription>, DecodeError> {
    if !read_bool(reader, base_offset, context)? {
        return Ok(None);
    }

    let primaries_position = reader.position();
    let primaries_value = read_u8(reader, 8, base_offset, context)?;
    let primaries = match primaries_value {
        1 => ColourPrimaries::Bt709,
        2 => ColourPrimaries::Unspecified,
        4 => ColourPrimaries::Bt470SystemM,
        5 => ColourPrimaries::Bt470SystemsBg,
        6 => ColourPrimaries::Smpte170M,
        7 => ColourPrimaries::Smpte240M,
        value => {
            return Err(malformed_reserved(
                base_offset,
                primaries_position,
                context,
                SyntaxField::ColourPrimaries,
                u32::from(value),
            ));
        }
    };

    let transfer_position = reader.position();
    let transfer_value = read_u8(reader, 8, base_offset, context)?;
    let transfer_characteristics = match transfer_value {
        1 => TransferCharacteristics::Bt709,
        2 => TransferCharacteristics::Unspecified,
        4 => TransferCharacteristics::Bt470SystemM,
        5 => TransferCharacteristics::Bt470SystemsBg,
        6 => TransferCharacteristics::Smpte170M,
        7 => TransferCharacteristics::Smpte240M,
        8 => TransferCharacteristics::Linear,
        value => {
            return Err(malformed_reserved(
                base_offset,
                transfer_position,
                context,
                SyntaxField::TransferCharacteristics,
                u32::from(value),
            ));
        }
    };

    let matrix_position = reader.position();
    let matrix_value = read_u8(reader, 8, base_offset, context)?;
    let matrix_coefficients = match matrix_value {
        1 => MatrixCoefficients::Bt709,
        2 => MatrixCoefficients::Unspecified,
        4 => MatrixCoefficients::Fcc,
        5 => MatrixCoefficients::Bt470SystemsBg,
        6 => MatrixCoefficients::Smpte170M,
        7 => MatrixCoefficients::Smpte240M,
        value => {
            return Err(malformed_reserved(
                base_offset,
                matrix_position,
                context,
                SyntaxField::MatrixCoefficients,
                u32::from(value),
            ));
        }
    };

    Ok(Some(ColourDescription {
        primaries,
        transfer_characteristics,
        matrix_coefficients,
    }))
}

/// Validates and combines sequence fields accepted by the decoder subset.
///
/// # Errors
///
/// Returns positional [`DecodeError::Unsupported`] for valid features outside
/// the milestone subset and [`DecodeError::Limit`] for dimensions above the
/// caller's configured bounds.
pub fn validate_sequence_subset(
    header: &SequenceHeader,
    extension: &SequenceExtension,
    limits: DecodeLimits,
) -> Result<SequenceParameters, DecodeError> {
    let (intra_quantizer_matrix, non_intra_quantizer_matrix) =
        validate_sequence_features(header, extension)?;

    let bit_rate_value = (u32::from(extension.bit_rate_extension) << 18) | header.bit_rate_value;
    if bit_rate_value == 0 {
        return Err(MalformedError {
            position: position_from(header.position, 32),
            context: SyntaxContext::SequenceSubset,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::BitRate,
            },
        }
        .into());
    }
    let vbv_buffer_size_value = (u32::from(extension.vbv_buffer_size_extension) << 10)
        | u32::from(header.vbv_buffer_size_value);
    let width =
        (u16::from(extension.horizontal_size_extension) << 12) | header.horizontal_size_value;
    let height = (u16::from(extension.vertical_size_extension) << 12) | header.vertical_size_value;

    validate_mpml_parameters(header, width, height, bit_rate_value, vbv_buffer_size_value)?;
    if width > limits.max_width || height > limits.max_height {
        return Err(LimitError {
            position: header.position,
            context: SyntaxContext::SequenceSubset,
            kind: LimitKind::Dimensions {
                width,
                height,
                max_width: limits.max_width,
                max_height: limits.max_height,
            },
        }
        .into());
    }

    Ok(SequenceParameters {
        position: header.position,
        width,
        height,
        bit_rate_value,
        vbv_buffer_size_value,
        intra_quantizer_matrix,
        non_intra_quantizer_matrix,
        aspect_ratio: header.aspect_ratio,
        progressive_sequence: extension.progressive_sequence,
        frame_rate: header.frame_rate,
        frame_rate_extension_n: extension.frame_rate_extension_n,
        frame_rate_extension_d: extension.frame_rate_extension_d,
        low_delay: extension.low_delay,
    })
}

fn validate_sequence_features(
    header: &SequenceHeader,
    extension: &SequenceExtension,
) -> Result<(IntraQuantizerMatrix, NonIntraQuantizerMatrix), DecodeError> {
    if header.constrained_parameters {
        return Err(MalformedError {
            position: position_from(header.position, 61),
            context: SyntaxContext::SequenceSubset,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::ConstrainedParametersFlag,
                value: 1,
            },
        }
        .into());
    }
    let intra_quantizer_matrix = validate_intra_quantizer_matrix(header)?;
    let non_intra_quantizer_matrix = if let Some(non_intra) = header.non_intra_quantizer_matrix {
        let flag_offset = INTRA_MATRIX_DATA_OFFSET_BITS
            + usize::from(header.intra_quantizer_matrix.is_some()) * MATRIX_VALUE_COUNT * 8;
        validate_non_intra_matrix_download(
            &non_intra,
            position_from(header.position, flag_offset + 1),
            SyntaxContext::SequenceSubset,
        )?
    } else {
        NonIntraQuantizerMatrix::DEFAULT
    };
    if extension.profile_and_level_indication != MAIN_PROFILE_MAIN_LEVEL {
        return Err(UnsupportedError {
            position: position_from(extension.position, 4),
            context: SyntaxContext::SequenceSubset,
            kind: UnsupportedKind::ProfileAndLevel {
                indication: extension.profile_and_level_indication,
            },
        }
        .into());
    }
    if extension.chroma_format != ChromaFormat::Chroma420 {
        return Err(UnsupportedError {
            position: position_from(extension.position, 13),
            context: SyntaxContext::SequenceSubset,
            kind: UnsupportedKind::ChromaFormat {
                value: match extension.chroma_format {
                    ChromaFormat::Chroma420 => 1,
                    ChromaFormat::Chroma422 => 2,
                    ChromaFormat::Chroma444 => 3,
                },
            },
        }
        .into());
    }
    if header.aspect_ratio == AspectRatio::Ratio221By1 {
        return Err(profile_value_error(
            position_from(header.position, 24),
            SyntaxField::AspectRatioInformation,
            4,
        ));
    }
    if extension.frame_rate_extension_n != 0 {
        return Err(profile_value_error(
            position_from(extension.position, 41),
            SyntaxField::FrameRateExtensionN,
            u64::from(extension.frame_rate_extension_n),
        ));
    }
    if extension.frame_rate_extension_d != 0 {
        return Err(profile_value_error(
            position_from(extension.position, 43),
            SyntaxField::FrameRateExtensionD,
            u64::from(extension.frame_rate_extension_d),
        ));
    }
    Ok((intra_quantizer_matrix, non_intra_quantizer_matrix))
}

fn validate_intra_quantizer_matrix(
    header: &SequenceHeader,
) -> Result<IntraQuantizerMatrix, DecodeError> {
    let Some(transmitted) = header.intra_quantizer_matrix else {
        return Ok(IntraQuantizerMatrix::DEFAULT);
    };
    validate_intra_matrix_download(
        &transmitted,
        position_from(header.position, INTRA_MATRIX_DATA_OFFSET_BITS),
        SyntaxContext::SequenceSubset,
    )
}

pub(crate) fn validate_intra_matrix_download(
    transmitted: &[u8; MATRIX_VALUE_COUNT],
    data_position: StreamPosition,
    context: SyntaxContext,
) -> Result<IntraQuantizerMatrix, DecodeError> {
    if transmitted[0] != 8 {
        return Err(MalformedError {
            position: data_position,
            context,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::QuantizerMatrix,
                value: u32::from(transmitted[0]),
            },
        }
        .into());
    }
    validate_nonzero_matrix_download(transmitted, data_position, context)?;

    let mut raster = [0_u8; MATRIX_VALUE_COUNT];
    for (scan_index, &value) in transmitted.iter().enumerate() {
        raster[ZIGZAG_TO_RASTER[scan_index]] = value;
    }
    IntraQuantizerMatrix::from_raster_order(raster)
        .map_err(|_| unreachable!("validated transmitted matrix must remain valid after scan"))
}

pub(crate) fn validate_non_intra_matrix_download(
    transmitted: &[u8; MATRIX_VALUE_COUNT],
    data_position: StreamPosition,
    context: SyntaxContext,
) -> Result<NonIntraQuantizerMatrix, DecodeError> {
    validate_nonzero_matrix_download(transmitted, data_position, context)?;
    let mut raster = [0_u8; MATRIX_VALUE_COUNT];
    for (scan_index, &value) in transmitted.iter().enumerate() {
        raster[ZIGZAG_TO_RASTER[scan_index]] = value;
    }
    NonIntraQuantizerMatrix::from_raster_order(raster)
        .map_err(|_| unreachable!("validated transmitted matrix must remain non-zero after scan"))
}

pub(crate) fn validate_nonzero_matrix_download(
    transmitted: &[u8; MATRIX_VALUE_COUNT],
    data_position: StreamPosition,
    context: SyntaxContext,
) -> Result<(), DecodeError> {
    if let Some(index) = transmitted.iter().position(|&value| value == 0) {
        return Err(MalformedError {
            position: position_from(data_position, index * 8),
            context,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::QuantizerMatrix,
            },
        }
        .into());
    }
    Ok(())
}

fn validate_mpml_parameters(
    header: &SequenceHeader,
    width: u16,
    height: u16,
    bit_rate_value: u32,
    vbv_buffer_size_value: u32,
) -> Result<(), DecodeError> {
    if bit_rate_value > MPML_MAX_BIT_RATE_VALUE {
        return Err(profile_limit_error(
            position_from(header.position, 32),
            SyntaxField::BitRate,
            u64::from(bit_rate_value),
            u64::from(MPML_MAX_BIT_RATE_VALUE),
        ));
    }

    if vbv_buffer_size_value > MPML_MAX_VBV_BUFFER_SIZE_VALUE {
        return Err(profile_limit_error(
            position_from(header.position, 51),
            SyntaxField::VbvBufferSize,
            u64::from(vbv_buffer_size_value),
            u64::from(MPML_MAX_VBV_BUFFER_SIZE_VALUE),
        ));
    }

    if width > MPML_MAX_WIDTH {
        return Err(profile_limit_error(
            header.position,
            SyntaxField::HorizontalSize,
            u64::from(width),
            u64::from(MPML_MAX_WIDTH),
        ));
    }
    if height > MPML_MAX_HEIGHT {
        return Err(profile_limit_error(
            position_from(header.position, 12),
            SyntaxField::VerticalSize,
            u64::from(height),
            u64::from(MPML_MAX_HEIGHT),
        ));
    }

    if height > 480 && header.frame_rate != FrameRate::Fps25 {
        return Err(MalformedError {
            position: position_from(header.position, 28),
            context: SyntaxContext::SequenceSubset,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::FrameRateCode,
                expected: frame_rate_code(FrameRate::Fps25),
                actual: frame_rate_code(header.frame_rate),
            },
        }
        .into());
    }

    let (frame_rate_numerator, frame_rate_denominator) = header.frame_rate.ratio();
    if frame_rate_numerator > MPML_MAX_FRAME_RATE * frame_rate_denominator {
        return Err(profile_limit_error(
            position_from(header.position, 28),
            SyntaxField::FrameRateCode,
            u64::from(frame_rate_numerator),
            u64::from(MPML_MAX_FRAME_RATE * frame_rate_denominator),
        ));
    }
    let luma_sample_rate_numerator = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(u64::from(frame_rate_numerator));
    let luma_sample_rate_limit =
        MPML_MAX_LUMA_SAMPLE_RATE.saturating_mul(u64::from(frame_rate_denominator));
    if luma_sample_rate_numerator > luma_sample_rate_limit {
        return Err(profile_limit_error(
            header.position,
            SyntaxField::LumaSampleRate,
            luma_sample_rate_numerator,
            luma_sample_rate_limit,
        ));
    }
    Ok(())
}

const fn frame_rate_code(frame_rate: FrameRate) -> u32 {
    match frame_rate {
        FrameRate::Fps23_976 => 1,
        FrameRate::Fps24 => 2,
        FrameRate::Fps25 => 3,
        FrameRate::Fps29_97 => 4,
        FrameRate::Fps30 => 5,
        FrameRate::Fps50 => 6,
        FrameRate::Fps59_94 => 7,
        FrameRate::Fps60 => 8,
    }
}

pub(crate) fn require_start_code(
    unit: StartCodeUnit<'_>,
    expected: u8,
    context: SyntaxContext,
) -> Result<(), DecodeError> {
    if unit.start_code.code == expected {
        Ok(())
    } else {
        Err(MalformedError {
            position: StreamPosition::byte(unit.start_code.prefix_offset.saturating_add(3)),
            context,
            kind: MalformedKind::UnexpectedStartCode {
                expected,
                actual: unit.start_code.code,
            },
        }
        .into())
    }
}

pub(crate) fn read_matrix(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<[u8; 64], DecodeError> {
    let mut matrix = [0_u8; 64];
    for value in &mut matrix {
        *value = read_u8(reader, 8, base_offset, context)?;
    }
    Ok(matrix)
}

pub(crate) fn require_zero_tail(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<(), DecodeError> {
    while !reader.is_empty() {
        let position = reader.position();
        if read_bool(reader, base_offset, context)? {
            return Err(MalformedError {
                position: StreamPosition::from_relative_bits(base_offset, position),
                context,
                kind: MalformedKind::NonZeroPadding,
            }
            .into());
        }
    }
    Ok(())
}

#[cfg_attr(feature = "esp32p4-iram-hot", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-iram-hot", unsafe(link_section = ".iram1"))]
pub(crate) fn read_bool(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<bool, DecodeError> {
    reader
        .read_bool()
        .map_err(|error| map_reader_error(error, base_offset, context))
}

#[cfg_attr(feature = "esp32p4-iram-hot", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-iram-hot", unsafe(link_section = ".iram1"))]
pub(crate) fn read_bits(
    reader: &mut BitReader<'_>,
    count: u8,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<u32, DecodeError> {
    reader
        .read_bits(count)
        .map_err(|error| map_reader_error(error, base_offset, context))
}

pub(crate) fn read_u8(
    reader: &mut BitReader<'_>,
    count: u8,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<u8, DecodeError> {
    let value = read_bits(reader, count, base_offset, context)?;
    let Ok(value) = u8::try_from(value) else {
        unreachable!("fixed-width syntax read must fit u8");
    };
    Ok(value)
}

pub(crate) fn read_u16(
    reader: &mut BitReader<'_>,
    count: u8,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<u16, DecodeError> {
    let value = read_bits(reader, count, base_offset, context)?;
    let Ok(value) = u16::try_from(value) else {
        unreachable!("fixed-width syntax read must fit u16");
    };
    Ok(value)
}

pub(crate) fn read_marker(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    context: SyntaxContext,
) -> Result<(), DecodeError> {
    reader
        .read_marker_bit()
        .map_err(|error| map_reader_error(error, base_offset, context))
}

fn map_reader_error(
    error: BitReaderError,
    base_offset: u64,
    context: SyntaxContext,
) -> DecodeError {
    match error {
        BitReaderError::EndOfInput {
            position,
            requested,
            remaining,
        } => IncompleteError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context,
            needed_bits: usize::from(requested),
            remaining_bits: remaining,
        }
        .into(),
        BitReaderError::MarkerBitZero { position } => MalformedError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context,
            kind: MalformedKind::ExpectedMarkerBit,
        }
        .into(),
        BitReaderError::WidthTooLarge { .. } => {
            unreachable!("MPEG syntax fields never request more than 32 bits")
        }
    }
}

pub(crate) fn malformed_zero(
    base_offset: u64,
    relative_bits: usize,
    context: SyntaxContext,
    field: SyntaxField,
) -> DecodeError {
    MalformedError {
        position: StreamPosition::from_relative_bits(base_offset, relative_bits),
        context,
        kind: MalformedKind::ZeroValue { field },
    }
    .into()
}

pub(crate) fn malformed_reserved(
    base_offset: u64,
    relative_bits: usize,
    context: SyntaxContext,
    field: SyntaxField,
    value: u32,
) -> DecodeError {
    MalformedError {
        position: StreamPosition::from_relative_bits(base_offset, relative_bits),
        context,
        kind: MalformedKind::ReservedValue { field, value },
    }
    .into()
}

fn profile_value_error(position: StreamPosition, field: SyntaxField, value: u64) -> DecodeError {
    UnsupportedError {
        position,
        context: SyntaxContext::SequenceSubset,
        kind: UnsupportedKind::ProfileValue { field, value },
    }
    .into()
}

fn profile_limit_error(
    position: StreamPosition,
    field: SyntaxField,
    value: u64,
    maximum: u64,
) -> DecodeError {
    UnsupportedError {
        position,
        context: SyntaxContext::SequenceSubset,
        kind: UnsupportedKind::ProfileLimit {
            field,
            value,
            maximum,
        },
    }
    .into()
}

pub(crate) fn position_from(base: StreamPosition, relative_bits: usize) -> StreamPosition {
    let absolute_bits = usize::from(base.bit_offset).saturating_add(relative_bits);
    StreamPosition::from_relative_bits(base.byte_offset, absolute_bits)
}
