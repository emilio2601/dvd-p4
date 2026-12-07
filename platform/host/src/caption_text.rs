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

use dvd_p4_playback::caption_render::{CaptionCanvas, compose_captions};

/// Two bounded caption states: the displayed screen and one prepared successor.
/// Preparation records coverage, not RGBA pixels, so glyph edges still blend
/// correctly with the DVD subpicture that is visible at presentation time.
#[derive(Default)]
pub struct CaptionPainter {
    current: Option<Prepared>,
    next: Option<Prepared>,
}

struct Prepared {
    size: (u16, u16),
    screen: Box<Screen>,
    flash: bool,
    operations: Vec<Operation>,
    bounds: Option<dvd_p4_companion_protocol::overlay::OverlayRect>,
}

enum Operation {
    Fill(core::ops::Range<usize>, [u8; 4]),
    Blend(usize, [u8; 3], f32),
}

impl CaptionCanvas for Prepared {
    fn pixel_count(&self) -> usize {
        usize::from(self.size.0) * usize::from(self.size.1)
    }
    fn fill(&mut self, range: core::ops::Range<usize>, rgba: [u8; 4]) {
        self.include_pixels(range.clone());
        self.operations.push(Operation::Fill(range, rgba));
    }
    fn blend(&mut self, at: usize, rgb: [u8; 3], coverage: f32) {
        self.include_pixels(at..at + 1);
        self.operations.push(Operation::Blend(at, rgb, coverage));
    }
}

impl Prepared {
    fn include_pixels(&mut self, range: core::ops::Range<usize>) {
        let end = range.end.min(self.pixel_count());
        if range.start >= end {
            return;
        }
        let width = usize::from(self.size.0);
        let top = range.start / width;
        let bottom = (end - 1) / width;
        let (left, right) = if top == bottom {
            (range.start % width, (end - 1) % width + 1)
        } else {
            (0, width)
        };
        let rect = dvd_p4_companion_protocol::overlay::OverlayRect {
            x: u16::try_from(left).expect("canvas x"),
            y: u16::try_from(top).expect("canvas y"),
            width: u16::try_from(right - left).expect("canvas width"),
            height: u16::try_from(bottom - top + 1).expect("canvas height"),
        };
        self.bounds = crate::video::subtitle_raster::union(self.bounds, Some(rect));
    }

    fn matches(&self, size: (u16, u16), screen: &Screen, flash: bool) -> bool {
        self.size == size
            && self.flash == flash
            && self
                .screen
                .iter()
                .zip(screen)
                .all(|(a, b)| a == b || (a.glyph == '\0' && b.glyph == '\0'))
    }
}

impl CaptionPainter {
    fn phase(screen: &Screen, flash: bool) -> bool {
        flash && screen.iter().any(|c| c.flash && c.glyph != '\0')
    }

    /// Prepares a future screen without publishing it or advancing DVD state.
    /// Returns whether rasterization was needed.
    /// # Errors
    /// Rejects invalid canvas dimensions or an unavailable local font.
    pub fn prepare(
        &mut self,
        size: (u16, u16),
        screen: &Screen,
        flash: bool,
    ) -> Result<bool, VideoSinkError> {
        let flash = Self::phase(screen, flash);
        if self
            .current
            .as_ref()
            .is_some_and(|p| p.matches(size, screen, flash))
            || self
                .next
                .as_ref()
                .is_some_and(|p| p.matches(size, screen, flash))
        {
            return Ok(false);
        }
        let mut prepared = Prepared {
            size,
            screen: Box::new(*screen),
            flash,
            operations: Vec::new(),
            bounds: None,
        };
        compose_captions(&mut prepared, size, screen, flash, &mut HostGlyphs).map_err(|error| {
            match error {
                dvd_p4_playback::caption_render::RenderError::InvalidCanvas => {
                    VideoSinkError::InvalidConfiguration
                }
                dvd_p4_playback::caption_render::RenderError::Glyph(error) => error,
            }
        })?;
        self.next = Some(prepared);
        Ok(true)
    }

    /// Applies only the requested visible screen. Returns true for a cache hit.
    /// # Errors
    /// Rejects invalid canvas dimensions or an unavailable local font.
    pub fn paint(
        &mut self,
        pixels: &mut [u8],
        size: (u16, u16),
        screen: &Screen,
        flash: bool,
    ) -> Result<bool, VideoSinkError> {
        if usize::from(size.0) * usize::from(size.1) * 4 != pixels.len() {
            return Err(VideoSinkError::InvalidConfiguration);
        }
        let hit = !self.prepare(size, screen, flash)?;
        let phase = Self::phase(screen, flash);
        if !self
            .current
            .as_ref()
            .is_some_and(|p| p.matches(size, screen, phase))
        {
            self.current = self.next.take();
        }
        if let Some(prepared) = &self.current {
            for operation in &prepared.operations {
                match operation {
                    Operation::Fill(range, rgba) => {
                        CaptionCanvas::fill(pixels, range.clone(), *rgba);
                    }
                    Operation::Blend(at, rgb, coverage) => pixels.blend(*at, *rgb, *coverage),
                }
            }
        }
        Ok(hit)
    }

    /// Bounds of all writes from the last painted screen, including overhang.
    #[must_use]
    pub fn painted_bounds(&self) -> Option<dvd_p4_companion_protocol::overlay::OverlayRect> {
        self.current.as_ref().and_then(|p| p.bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_cea608::Cell;
    use dvd_p4_playback::caption_render::{GlyphPlacement, GlyphRasterizer};

    struct Glyphs;
    impl GlyphRasterizer for Glyphs {
        type Error = std::convert::Infallible;
        fn draw(
            &mut self,
            _: char,
            p: GlyphPlacement,
            emit: &mut dyn FnMut(f32, f32, f32),
        ) -> Result<(), Self::Error> {
            // Include overhang outside the black cell: it must blend with SPU.
            emit(p.left - 2.0, p.baseline, 0.25);
            emit(p.left, p.baseline, 0.5);
            Ok(())
        }
    }

    #[test]
    fn prepared_caption_preserves_blending_and_future_screen_is_not_visible() {
        let size = (320, 150);
        let mut screen = [Cell::EMPTY; 480];
        screen[0] = Cell {
            glyph: 'X',
            colour: 4,
            underline: true,
            flash: true,
            italics: true,
        };
        let make = |screen: Screen, flash| {
            let mut p = Prepared {
                size,
                screen: Box::new(screen),
                flash,
                operations: Vec::new(),
                bounds: None,
            };
            compose_captions(&mut p, size, &screen, flash, &mut Glyphs).unwrap();
            p
        };
        let mut future = screen;
        future[0].colour = 1;
        let mut painter = CaptionPainter {
            current: Some(make(screen, true)),
            next: Some(make(future, true)),
        };
        for (visible, flash) in [(screen, true), (future, true), (future, false)] {
            if !flash {
                painter.next = Some(make(visible, flash));
            }
            let mut expected = vec![37; 320 * 150 * 4];
            dvd_p4_playback::caption_render::paint_captions(
                &mut expected,
                size,
                &visible,
                flash,
                &mut Glyphs,
            )
            .unwrap();
            let mut actual = vec![37; expected.len()];
            assert!(painter.paint(&mut actual, size, &visible, flash).unwrap());
            assert_eq!(actual, expected);
            let bounds = painter.painted_bounds().expect("visible caption writes");
            for (i, pixel) in actual.as_chunks::<4>().0.iter().enumerate() {
                if *pixel != [37; 4] {
                    let x = i % usize::from(size.0);
                    let y = i / usize::from(size.0);
                    assert!(
                        (usize::from(bounds.x)..usize::from(bounds.x + bounds.width)).contains(&x)
                    );
                    assert!(
                        (usize::from(bounds.y)..usize::from(bounds.y + bounds.height)).contains(&y)
                    );
                }
            }
            // An empty screen must remove captions without erasing the SPU.
        }
        let mut pixels = vec![37; 320 * 150 * 4];
        painter
            .paint(&mut pixels, size, &[Cell::EMPTY; 480], true)
            .unwrap();
        assert!(pixels.iter().all(|&p| p == 37));
        assert_eq!(painter.painted_bounds(), None);
    }

    #[test]
    fn cache_key_checks_size_and_visible_attributes_but_ignores_empty_cells() {
        let size = (320, 150);
        let mut painter = CaptionPainter::default();
        let mut screen = [Cell::EMPTY; 480];
        assert!(painter.prepare(size, &screen, true).unwrap());
        screen[0].colour = 3;
        assert!(!painter.prepare(size, &screen, false).unwrap());
        assert!(painter.prepare((640, 480), &screen, false).unwrap());
    }
}
