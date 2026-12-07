//! Shared caption grid composition. Sources and display policy: docs/CEA608.md.
use dvd_p4_cea608::Screen;

/// Glyph placement in native video coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphPlacement {
    pub left: f32,
    pub baseline: f32,
    pub cell_width: f32,
    pub font_size: f32,
}

/// Platform glyph rasterization. The implementation emits coverage samples
/// in native video coordinates. Shared composition applies colour and italics.
pub trait GlyphRasterizer {
    type Error;
    /// Centres a glyph in its cell and emits coverage from 0 through 1.
    /// # Errors
    /// Returns a platform font or rasterization error.
    fn draw(
        &mut self,
        glyph: char,
        placement: GlyphPlacement,
        emit: &mut dyn FnMut(f32, f32, f32),
    ) -> Result<(), Self::Error>;
}

#[derive(Debug, PartialEq)]
pub enum RenderError<E> {
    InvalidCanvas,
    Glyph(E),
}

/// Target for caption composition. Offsets and ranges count RGBA pixels.
/// A recorder can retain these operations without changing the visible overlay.
pub trait CaptionCanvas {
    fn pixel_count(&self) -> usize;
    fn fill(&mut self, range: core::ops::Range<usize>, rgba: [u8; 4]);
    fn blend(&mut self, at: usize, rgb: [u8; 3], coverage: f32);
}

impl CaptionCanvas for [u8] {
    fn pixel_count(&self) -> usize {
        self.len() / 4
    }
    fn fill(&mut self, range: core::ops::Range<usize>, rgba: [u8; 4]) {
        for pixel in self[range.start * 4..range.end * 4].as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&rgba);
        }
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn blend(&mut self, at: usize, rgb: [u8; 3], coverage: f32) {
        let pixel = &mut self[at * 4..at * 4 + 4];
        for n in 0..3 {
            pixel[n] = (f32::from(rgb[n]) * coverage + f32::from(pixel[n]) * (1.0 - coverage))
                .round() as u8;
        }
        pixel[3] = 255;
    }
}

/// Composites captions into the same picture-coordinate canvas as DVD subtitles.
/// # Errors
/// Rejects invalid canvas dimensions or a glyph renderer failure.
pub fn paint_captions<R: GlyphRasterizer>(
    pixels: &mut [u8],
    size: (u16, u16),
    screen: &Screen,
    flash_on: bool,
    rasterizer: &mut R,
) -> Result<(), RenderError<R::Error>> {
    if !pixels.len().is_multiple_of(4) {
        return Err(RenderError::InvalidCanvas);
    }
    compose_captions(pixels, size, screen, flash_on, rasterizer)
}

/// Composes or records a caption screen with the same clipping and blend order.
/// # Errors
/// Rejects invalid canvas dimensions or a glyph renderer failure.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)] // Bounded picture coordinates; clipped before indexing.
pub fn compose_captions<R: GlyphRasterizer, C: CaptionCanvas + ?Sized>(
    canvas: &mut C,
    size: (u16, u16),
    screen: &Screen,
    flash_on: bool,
    rasterizer: &mut R,
) -> Result<(), RenderError<R::Error>> {
    let (w, h) = (usize::from(size.0), usize::from(size.1));
    if w == 0 || h == 0 || w.checked_mul(h) != Some(canvas.pixel_count()) {
        return Err(RenderError::InvalidCanvas);
    }
    if screen.iter().all(|c| c.glyph == '\0') {
        return Ok(());
    }
    let cw = f32::from(size.0) * 0.8 / 32.0;
    let ch = f32::from(size.1) * 0.8 / 15.0;
    let left = f32::from(size.0) * 0.1;
    let top = f32::from(size.1) * 0.1;
    for (i, _) in screen.iter().enumerate().filter(|(_, c)| c.glyph != '\0') {
        let x0 = left + (i % 32) as f32 * cw;
        let y0 = top + (i / 32) as f32 * ch;
        for y in y0 as usize..((y0 + ch).ceil() as usize).min(h) {
            canvas.fill(
                y * w + x0 as usize..y * w + ((x0 + cw).ceil() as usize).min(w),
                [0, 0, 0, 255],
            );
        }
    }
    for (i, cell) in screen.iter().enumerate().filter(|(_, c)| c.glyph != '\0') {
        if cell.flash && !flash_on {
            continue;
        }
        let rgb = match cell.colour {
            1 => [0, 255, 0],
            2 => [0, 0, 255],
            3 => [0, 255, 255],
            4 => [255, 0, 0],
            5 => [255, 255, 0],
            6 => [255, 0, 255],
            _ => [255, 255, 255],
        };
        let x0 = left + (i % 32) as f32 * cw;
        let y0 = top + (i / 32) as f32 * ch;
        let placement = GlyphPlacement {
            left: x0,
            baseline: y0 + ch * 0.8,
            cell_width: cw,
            font_size: ch * 1.25,
        };
        rasterizer
            .draw(cell.glyph, placement, &mut |x, yf, coverage| {
                if !x.is_finite() || !yf.is_finite() || !coverage.is_finite() {
                    return;
                }
                let coverage = coverage.clamp(0.0, 1.0);
                let xf = x + if cell.italics {
                    (y0 + ch - yf) * 0.15
                } else {
                    0.0
                };
                if xf < 0.0 || yf < 0.0 || xf >= w as f32 || yf >= h as f32 {
                    return;
                }
                canvas.blend(yf as usize * w + xf as usize, rgb, coverage);
            })
            .map_err(RenderError::Glyph)?;
        if cell.underline {
            let y = (y0 + ch * 0.9) as usize;
            if y < h {
                canvas.fill(
                    y * w + x0 as usize..y * w + ((x0 + cw) as usize).min(w),
                    [rgb[0], rgb[1], rgb[2], 255],
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_cea608::Cell;
    use std::convert::Infallible;

    #[derive(Default)]
    struct Glyphs(Vec<(char, GlyphPlacement)>);
    impl GlyphRasterizer for Glyphs {
        type Error = Infallible;
        fn draw(
            &mut self,
            glyph: char,
            placement: GlyphPlacement,
            emit: &mut dyn FnMut(f32, f32, f32),
        ) -> Result<(), Self::Error> {
            self.0.push((glyph, placement));
            // Independent coverage samples, without any font file.
            emit(placement.left, 16.0, 0.5);
            emit(-1.0, -1.0, 1.0);
            emit(f32::NAN, 16.0, 1.0);
            Ok(())
        }
    }
    fn pixel(pixels: &[u8], x: usize, y: usize) -> &[u8] {
        &pixels[(y * 320 + x) * 4..(y * 320 + x + 1) * 4]
    }
    #[test]
    fn shared_grid_applies_background_colour_italics_underline_and_flash() {
        let mut screen = [Cell::EMPTY; 480];
        screen[0] = Cell {
            glyph: 'H',
            colour: 4,
            underline: true,
            italics: true,
            flash: true,
        };
        let mut pixels = vec![17; 320 * 150 * 4];
        let mut glyphs = Glyphs::default();
        paint_captions(&mut pixels, (320, 150), &screen, true, &mut glyphs).unwrap();
        assert_eq!(glyphs.0.len(), 1);
        assert_eq!(glyphs.0[0].0, 'H');
        assert!((glyphs.0[0].1.left - 32.0).abs() < 0.001);
        assert!((glyphs.0[0].1.cell_width - 8.0).abs() < 0.001);
        assert_eq!(pixel(&pixels, 31, 15), &[17; 4]);
        assert_eq!(pixel(&pixels, 32, 15), &[0, 0, 0, 255]);
        assert_eq!(pixel(&pixels, 33, 16), &[128, 0, 0, 255]);
        assert_eq!(pixel(&pixels, 32, 22), &[255, 0, 0, 255]);
        paint_captions(&mut pixels, (320, 150), &screen, false, &mut glyphs).unwrap();
        assert_eq!(glyphs.0.len(), 1);
        assert_eq!(pixel(&pixels, 33, 16), &[0, 0, 0, 255]);
        assert_eq!(pixel(&pixels, 32, 22), &[0, 0, 0, 255]);
    }

    #[test]
    fn empty_screen_preserves_subpictures_and_invalid_canvas_is_rejected() {
        let screen = [Cell::EMPTY; 480];
        let mut pixels = [123; 16];
        let mut glyphs = Glyphs::default();
        paint_captions(&mut pixels, (2, 2), &screen, true, &mut glyphs).unwrap();
        assert_eq!(pixels, [123; 16]);
        assert!(glyphs.0.is_empty());
        assert_eq!(
            paint_captions(&mut pixels[..15], (2, 2), &screen, true, &mut glyphs),
            Err(RenderError::InvalidCanvas)
        );
        assert_eq!(
            paint_captions(&mut [], (0, 2), &screen, true, &mut glyphs),
            Err(RenderError::InvalidCanvas)
        );
    }
}
