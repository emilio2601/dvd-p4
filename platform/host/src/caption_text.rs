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
/// Composites captions into the same picture-coordinate canvas as DVD subtitles.
/// # Errors
/// Rejects invalid canvas dimensions or an unavailable local font.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)] // Bounded picture coordinates; clipped before indexing.
pub fn paint_captions(
    pixels: &mut [u8],
    size: (u16, u16),
    screen: &Screen,
    flash_on: bool,
) -> Result<(), VideoSinkError> {
    let (w, h) = (usize::from(size.0), usize::from(size.1));
    if w == 0 || h == 0 || w.checked_mul(h).and_then(|n| n.checked_mul(4)) != Some(pixels.len()) {
        return Err(VideoSinkError::InvalidConfiguration);
    }
    if screen.iter().all(|c| c.glyph == '\0') {
        return Ok(());
    }
    let font = font()?;
    let cw = f32::from(size.0) * 0.8 / 32.0;
    let ch = f32::from(size.1) * 0.8 / 15.0;
    let left = f32::from(size.0) * 0.1;
    let top = f32::from(size.1) * 0.1;
    let scaled = font.as_scaled(ch * 1.25);
    for (i, _) in screen.iter().enumerate().filter(|(_, c)| c.glyph != '\0') {
        let x0 = left + (i % 32) as f32 * cw;
        let y0 = top + (i / 32) as f32 * ch;
        for y in y0 as usize..((y0 + ch).ceil() as usize).min(h) {
            for x in x0 as usize..((x0 + cw).ceil() as usize).min(w) {
                pixels[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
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
        let mut glyph = scaled.scaled_glyph(cell.glyph);
        glyph.position = point(x0 + (cw - scaled.h_advance(glyph.id)) * 0.5, y0 + ch * 0.8);
        if let Some(outline) = font.outline_glyph(glyph) {
            let bounds = outline.px_bounds();
            outline.draw(|x, y, coverage| {
                let yf = bounds.min.y + y as f32;
                let xf = bounds.min.x
                    + x as f32
                    + if cell.italics {
                        (y0 + ch - yf) * 0.15
                    } else {
                        0.0
                    };
                if xf < 0.0 || yf < 0.0 || xf >= w as f32 || yf >= h as f32 {
                    return;
                }
                let at = (yf as usize * w + xf as usize) * 4;
                for n in 0..3 {
                    pixels[at + n] = (f32::from(rgb[n]) * coverage
                        + f32::from(pixels[at + n]) * (1.0 - coverage))
                        .round() as u8;
                }
                pixels[at + 3] = 255;
            });
        }
        if cell.underline {
            let y = (y0 + ch * 0.9) as usize;
            if y < h {
                for x in x0 as usize..((x0 + cw) as usize).min(w) {
                    pixels[(y * w + x) * 4..(y * w + x) * 4 + 4]
                        .copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
            }
        }
    }
    Ok(())
}
