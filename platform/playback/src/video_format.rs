//! Shared DVD video format decisions for local and P4 playback.
use dvd_p4_mpeg2::{AspectRatio, DecodedFrame, MatrixCoefficients, VideoFormat};
use dvd_p4_player_core::presentation::{
    ColourMatrix, PixelFormat, VideoConfig, VideoFrame, VideoRange,
};

/// Builds the presentation format from one MPEG-2 sequence format.
///
/// # Errors
/// Rejects a colour matrix that the DVD output path cannot display.
pub fn video_config(epoch: u32, format: VideoFormat) -> Result<VideoConfig, &'static str> {
    if format.sequence_display.is_some_and(|display| {
        display.colour_description.is_some_and(|colour| {
            !matches!(
                colour.matrix_coefficients,
                MatrixCoefficients::Unspecified
                    | MatrixCoefficients::Bt470SystemsBg
                    | MatrixCoefficients::Smpte170M
            )
        })
    }) {
        return Err("unsupported video colour matrix");
    }
    let (display_aspect_num, display_aspect_den) = match format.aspect_ratio {
        AspectRatio::Square => (format.layout.visible_width, format.layout.visible_height),
        AspectRatio::Ratio4By3 => (4, 3),
        AspectRatio::Ratio16By9 => (16, 9),
        AspectRatio::Ratio221By1 => (221, 100),
    };
    Ok(VideoConfig {
        epoch,
        width: format.layout.visible_width,
        height: format.layout.visible_height,
        pixel_format: PixelFormat::Yuv420Planar,
        range: VideoRange::Limited,
        matrix: ColourMatrix::Bt601,
        frame_rate_num: format.frame_rate.numerator,
        frame_rate_den: format.frame_rate.denominator,
        display_aspect_num,
        display_aspect_den,
    })
}

/// Maps the MPEG-2 picture flags to the shared presentation flags.
pub fn picture_flags<B>(frame: &DecodedFrame<B>) -> u16 {
    let flags = frame.syntax.first_picture().coding.flags;
    (u16::from(flags.top_field_first()) * VideoFrame::TOP_FIELD_FIRST)
        | (u16::from(flags.repeat_first_field()) * VideoFrame::REPEAT_FIRST_FIELD)
        | (u16::from(flags.progressive_frame()) * VideoFrame::PROGRESSIVE_FRAME)
}
