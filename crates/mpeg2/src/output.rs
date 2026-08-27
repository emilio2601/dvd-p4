//! Decoded-picture format and presentation metadata from ITU-T H.262
//! (02/2000), second edition, clauses 6.3.3, 6.3.6, and 6.3.10.

use crate::{
    AspectRatio, ChromaFormat, FrameLayout, PictureCodingExtension, SequenceDisplay,
    SequenceParameters,
};

/// Exact sequence frame rate in frames per second.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExactFrameRate {
    /// Frames in the reduced ratio.
    pub numerator: u32,
    /// Seconds in the reduced ratio.
    pub denominator: u32,
}

/// Exact presentation duration in seconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PictureDuration {
    /// Seconds in the reduced ratio.
    pub numerator: u32,
    /// Denominator of the reduced ratio.
    pub denominator: u32,
}

/// Normative output cadence for one reconstructed picture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentationCadence {
    /// A progressive reconstructed frame is output this many times.
    ProgressiveFrames {
        /// Number of identical progressive-frame outputs.
        count: u8,
    },
}

/// Presentation metadata derived from validated sequence and picture flags.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentationInfo {
    /// Normative decoded-picture output pattern.
    pub cadence: PresentationCadence,
    /// Exact duration of the complete output pattern.
    pub duration: PictureDuration,
}

/// Stable format information emitted when a validated sequence becomes active.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoFormat {
    /// Visible and coded planar-frame layout.
    pub layout: FrameLayout,
    /// Display aspect ratio signalled by the sequence.
    pub aspect_ratio: AspectRatio,
    /// Exact extended sequence frame rate.
    pub frame_rate: ExactFrameRate,
    /// Accepted sequence scan mode.
    pub progressive_sequence: bool,
    /// Accepted chroma sampling format.
    pub chroma_format: ChromaFormat,
    /// Optional intended-display and source-colour metadata.
    pub sequence_display: Option<SequenceDisplay>,
}

impl VideoFormat {
    pub(crate) fn for_sequence(
        sequence: SequenceParameters,
        layout: FrameLayout,
        sequence_display: Option<SequenceDisplay>,
    ) -> Self {
        Self {
            layout,
            aspect_ratio: sequence.aspect_ratio,
            frame_rate: exact_frame_rate(sequence),
            progressive_sequence: true,
            chroma_format: ChromaFormat::Chroma420,
            sequence_display,
        }
    }
}

pub(crate) fn progressive_presentation(
    sequence: SequenceParameters,
    coding: PictureCodingExtension,
) -> PresentationInfo {
    let count = if !coding.flags.repeat_first_field() {
        1
    } else if coding.flags.top_field_first() {
        3
    } else {
        2
    };
    let rate = exact_frame_rate(sequence);
    PresentationInfo {
        cadence: PresentationCadence::ProgressiveFrames { count },
        duration: reduced_duration(rate.denominator * u32::from(count), rate.numerator),
    }
}

fn exact_frame_rate(sequence: SequenceParameters) -> ExactFrameRate {
    let (base_numerator, base_denominator) = sequence.frame_rate.ratio();
    let numerator = base_numerator * (u32::from(sequence.frame_rate_extension_n) + 1);
    let denominator = base_denominator * (u32::from(sequence.frame_rate_extension_d) + 1);
    let divisor = greatest_common_divisor(numerator, denominator);
    ExactFrameRate {
        numerator: numerator / divisor,
        denominator: denominator / divisor,
    }
}

fn reduced_duration(numerator: u32, denominator: u32) -> PictureDuration {
    let divisor = greatest_common_divisor(numerator, denominator);
    PictureDuration {
        numerator: numerator / divisor,
        denominator: denominator / divisor,
    }
}

const fn greatest_common_divisor(mut left: u32, mut right: u32) -> u32 {
    while right != 0 {
        let remainder = left % right;
        left = right;
        right = remainder;
    }
    if left == 0 { 1 } else { left }
}

#[cfg(test)]
mod tests {
    use crate::{
        AspectRatio, FrameRate, IntraDcPrecision, IntraQuantizerMatrix, PictureStructure,
        SequenceParameters, StreamPosition,
        output::{
            ExactFrameRate, PictureDuration, PresentationCadence, exact_frame_rate,
            progressive_presentation,
        },
        picture::{PictureCodingExtension, PictureCodingFlags},
    };

    fn sequence() -> SequenceParameters {
        SequenceParameters {
            position: StreamPosition::byte(0),
            width: 16,
            height: 16,
            bit_rate_value: 1,
            vbv_buffer_size_value: 1,
            intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
            non_intra_quantizer_matrix: crate::NonIntraQuantizerMatrix::DEFAULT,
            aspect_ratio: AspectRatio::Ratio4By3,
            frame_rate: FrameRate::Fps29_97,
            frame_rate_extension_n: 1,
            frame_rate_extension_d: 3,
            low_delay: false,
        }
    }

    #[test]
    fn reduces_extended_frame_rate_exactly() {
        assert_eq!(
            exact_frame_rate(sequence()),
            ExactFrameRate {
                numerator: 15_000,
                denominator: 1_001,
            }
        );
    }

    #[test]
    fn reduces_progressive_repetition_duration_exactly() {
        let coding = PictureCodingExtension {
            position: StreamPosition::byte(0),
            f_code: [[15; 2]; 2],
            intra_dc_precision: IntraDcPrecision::EightBit,
            picture_structure: PictureStructure::Frame,
            flags: PictureCodingFlags::from_test_bits((1 << 0) | (1 << 6)),
            composite_display: None,
        };
        let presentation = progressive_presentation(sequence(), coding);
        assert_eq!(
            presentation.cadence,
            PresentationCadence::ProgressiveFrames { count: 3 }
        );
        assert_eq!(
            presentation.duration,
            PictureDuration {
                numerator: 1_001,
                denominator: 5_000,
            }
        );
    }
}
