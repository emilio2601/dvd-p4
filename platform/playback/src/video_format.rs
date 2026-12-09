//! Shared DVD video format decisions for local and P4 playback.
use dvd_p4_mpeg2::{AspectRatio, DecodedFrame, MatrixCoefficients, VideoFormat};
use dvd_p4_player_core::presentation::{
    ColourMatrix, PixelFormat, VideoConfig, VideoFrame, VideoRange,
};

/// Builds the presentation format from one MPEG-2 sequence format.
///
/// # Errors
/// Rejects unsupported colour matrices or invalid display dimensions and aspect ratios.
pub fn video_config(epoch: u32, format: VideoFormat) -> Result<VideoConfig, &'static str> {
    let matrix = match format
        .sequence_display
        .and_then(|d| d.colour_description)
        .map_or(MatrixCoefficients::Unspecified, |c| c.matrix_coefficients)
    {
        MatrixCoefficients::Unspecified
        | MatrixCoefficients::Bt470SystemsBg
        | MatrixCoefficients::Smpte170M => ColourMatrix::Bt601,
        MatrixCoefficients::Fcc => ColourMatrix::Fcc,
        MatrixCoefficients::Bt709 | MatrixCoefficients::Smpte240M => {
            return Err("unsupported video colour matrix");
        }
    };
    let (display_aspect_num, display_aspect_den) = display_aspect(format)?;
    Ok(VideoConfig {
        epoch,
        width: format.layout.visible_width,
        height: format.layout.visible_height,
        pixel_format: PixelFormat::Yuv420Planar,
        range: VideoRange::Limited,
        matrix,
        frame_rate_num: format.frame_rate.numerator,
        frame_rate_den: format.frame_rate.denominator,
        display_aspect_num,
        display_aspect_den,
    })
}

// H.262 (02/2000), §§6.3.3, 6.3.6. DAR describes the display rectangle;
// presentation of the complete reconstructed frame preserves its sample aspect.
fn display_aspect(format: VideoFormat) -> Result<(u16, u16), &'static str> {
    frame_aspect(
        format.aspect_ratio,
        format.layout.visible_width,
        format.layout.visible_height,
        format.sequence_display.map(|display| {
            (
                display.display_horizontal_size,
                display.display_vertical_size,
            )
        }),
    )
}

fn frame_aspect(
    aspect: AspectRatio,
    width: u16,
    height: u16,
    display: Option<(u16, u16)>,
) -> Result<(u16, u16), &'static str> {
    let width = u64::from(width);
    let height = u64::from(height);
    let (mut numerator, mut denominator) = match aspect {
        AspectRatio::Square => (width, height),
        aspect => {
            let (n, d) = match aspect {
                AspectRatio::Ratio4By3 => (4, 3),
                AspectRatio::Ratio16By9 => (16, 9),
                AspectRatio::Ratio221By1 => (221, 100),
                AspectRatio::Square => unreachable!(),
            };
            let (display_width, display_height) =
                display.map_or((width, height), |(w, h)| (u64::from(w), u64::from(h)));
            (n * width * display_height, d * height * display_width)
        }
    };
    if numerator == 0 || denominator == 0 {
        return Err("invalid video display dimensions");
    }
    let (mut a, mut b) = (numerator, denominator);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    numerator /= a;
    denominator /= a;
    Ok((
        u16::try_from(numerator).map_err(|_| "video display aspect exceeds presentation limit")?,
        u16::try_from(denominator)
            .map_err(|_| "video display aspect exceeds presentation limit")?,
    ))
}

/// Maps the MPEG-2 picture flags to the shared presentation flags.
pub fn picture_flags<B>(frame: &DecodedFrame<B>) -> u16 {
    cadence_flags(frame.presentation.cadence)
}

fn cadence_flags(cadence: dvd_p4_mpeg2::PresentationCadence) -> u16 {
    use dvd_p4_mpeg2::{FieldParity, PresentationCadence};
    match cadence {
        PresentationCadence::InterlacedFields {
            first,
            count,
            progressive_frame,
        } => {
            (u16::from(first == FieldParity::Top) * VideoFrame::TOP_FIELD_FIRST)
                | (u16::from(count == 3) * VideoFrame::REPEAT_FIRST_FIELD)
                | (u16::from(progressive_frame) * VideoFrame::PROGRESSIVE_FRAME)
        }
        PresentationCadence::ProgressiveFrames { .. } => VideoFrame::PROGRESSIVE_FRAME,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_mpeg2::{FieldParity, PresentationCadence};

    #[test]
    fn display_rectangle_preserves_full_frame_sample_aspect() {
        use AspectRatio::{Ratio4By3, Ratio16By9, Square};
        assert_eq!(
            frame_aspect(Ratio4By3, 720, 480, Some((540, 480))),
            Ok((16, 9))
        );
        assert_eq!(frame_aspect(Ratio4By3, 720, 480, None), Ok((4, 3)));
        assert_eq!(
            frame_aspect(Ratio16By9, 720, 576, Some((720, 576))),
            Ok((16, 9))
        );
        assert_eq!(
            frame_aspect(Ratio4By3, 720, 480, Some((720, 360))),
            Ok((1, 1))
        );
        assert_eq!(frame_aspect(Square, 720, 480, Some((540, 480))), Ok((3, 2)));
        assert!(frame_aspect(Ratio4By3, 720, 480, Some((0, 480))).is_err());
    }

    #[test]
    fn output_flags_use_presentation_parity_and_repetition() {
        assert_eq!(
            cadence_flags(PresentationCadence::InterlacedFields {
                first: FieldParity::Top,
                count: 2,
                progressive_frame: false
            }),
            VideoFrame::TOP_FIELD_FIRST
        );
        assert_eq!(
            cadence_flags(PresentationCadence::InterlacedFields {
                first: FieldParity::Bottom,
                count: 2,
                progressive_frame: false
            }),
            0
        );
        assert_eq!(
            cadence_flags(PresentationCadence::InterlacedFields {
                first: FieldParity::Top,
                count: 3,
                progressive_frame: true
            }),
            VideoFrame::TOP_FIELD_FIRST
                | VideoFrame::REPEAT_FIRST_FIELD
                | VideoFrame::PROGRESSIVE_FRAME
        );
        assert_eq!(
            cadence_flags(PresentationCadence::ProgressiveFrames { count: 3 }),
            VideoFrame::PROGRESSIVE_FRAME
        );
    }
}
