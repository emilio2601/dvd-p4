//! Platform font rendering for the fixed caption grid. Fonts stay outside Git.
use crate::video::VideoSinkError;
use ab_glyph::{Font, FontArc, ScaleFont, point};
use dvd_p4_cea608::Screen;
use std::sync::OnceLock;
static FONT: OnceLock<Option<FontArc>> = OnceLock::new();
fn font() -> Result<&'static FontArc, VideoSinkError> {
    FONT.get_or_init(|| {
        let candidates = std::env::var_os("DVDP4_CC_FONT")
            .map(std::path::PathBuf::from)
            .into_iter()
            .chain(
                [
                    "/System/Library/Fonts/Supplemental/Courier New Bold.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
                    "C:/Windows/Fonts/consola.ttf",
                ]
                .map(std::path::PathBuf::from),
            );
        candidates
            .filter_map(|p| std::fs::read(p).ok())
            .find_map(|b| FontArc::try_from_vec(b).ok())
    })
    .as_ref()
    .ok_or_else(|| {
        VideoSinkError::Backend("CC font unavailable; set DVDP4_CC_FONT to a TrueType font".into())
    })
}
struct HostGlyphs;
impl dvd_p4_playback::caption_render::GlyphRasterizer for HostGlyphs {
    type Error = VideoSinkError;
    #[allow(clippy::cast_precision_loss)] // Glyph dimensions are bounded by the native video size.
    fn draw(
        &mut self,
        character: char,
        placement: dvd_p4_playback::caption_render::GlyphPlacement,
        emit: &mut dyn FnMut(f32, f32, f32),
    ) -> Result<(), Self::Error> {
        let font = font()?;
        let scaled = font.as_scaled(placement.font_size);
        let mut glyph = scaled.scaled_glyph(character);
        glyph.position = point(
            placement.left + (placement.cell_width - scaled.h_advance(glyph.id)) * 0.5,
            placement.baseline,
        );
        if let Some(outline) = font.outline_glyph(glyph) {
            let bounds = outline.px_bounds();
            outline.draw(|x, y, coverage| {
                emit(bounds.min.x + x as f32, bounds.min.y + y as f32, coverage);
            });
        }
        Ok(())
    }
}

/// Composites captions with the shared grid and a host font adapter.
/// # Errors
/// Rejects invalid canvas dimensions or an unavailable local font.
pub fn paint_captions(
    pixels: &mut [u8],
    size: (u16, u16),
    screen: &Screen,
    flash_on: bool,
) -> Result<(), VideoSinkError> {
    use dvd_p4_playback::caption_render::{self, RenderError};
    caption_render::paint_captions(pixels, size, screen, flash_on, &mut HostGlyphs).map_err(
        |error| match error {
            RenderError::InvalidCanvas => VideoSinkError::InvalidConfiguration,
            RenderError::Glyph(error) => error,
        },
    )
}
