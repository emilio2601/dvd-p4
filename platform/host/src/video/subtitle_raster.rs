//! Retained CPU storage for DVD subpictures and caption composition.
use dvd_p4_companion_protocol::overlay::OverlayRect;
use dvd_p4_playback::overlay::{Overlays, SpuCodeCache};
use std::io;

/// One composition canvas, cropped SPU scratch, and decoded pixel-code cache.
/// The canvas preserves native coordinates for caption blending. Only the old
/// occupied area is cleared, and only the authored SPU rectangle is rasterized.
pub struct SubtitleRaster {
    size: (u16, u16),
    canvas: Vec<u8>,
    cropped: Vec<u8>,
    codes: SpuCodeCache<Vec<u8>>,
    bounds: Option<OverlayRect>,
    damage: Option<OverlayRect>,
}

impl Default for SubtitleRaster {
    fn default() -> Self {
        Self {
            size: (0, 0),
            canvas: Vec::new(),
            cropped: Vec::new(),
            codes: SpuCodeCache::new(vec![0; 720 * 576]),
            bounds: None,
            damage: None,
        }
    }
}

impl SubtitleRaster {
    /// Call when replacing the overlay pipeline; its revision starts over.
    pub fn reset_pipeline(&mut self) {
        self.codes.invalidate();
    }

    /// Rebuilds changed SPU pixels and clears the previous composition bounds.
    /// Apply captions after this returns true, then include their painted bounds.
    /// # Errors
    /// Rejects malformed SPU data, invalid dimensions, or allocation failure.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        overlays: &mut Overlays,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
    ) -> io::Result<bool> {
        if !overlays.needs_render(pts, size, palette, action, enabled)? && self.size == size {
            return Ok(false);
        }
        if self.size != size {
            resize(
                &mut self.canvas,
                usize::from(size.0) * usize::from(size.1) * 4,
            )?;
            self.canvas.fill(0);
            self.bounds = None;
            self.size = size;
        }
        let previous = self.bounds;
        if let Some(rect) = previous {
            for row in super::dvd_overlay::rows(size.0, rect) {
                self.canvas[row].fill(0);
            }
        }
        let area = overlays
            .render_area(pts, size, enabled)?
            .map(|r| OverlayRect {
                x: r.left,
                y: r.top,
                width: r.right - r.left + 1,
                height: r.bottom - r.top + 1,
            });
        resize(&mut self.cropped, area.map_or(0, OverlayRect::byte_len))?;
        overlays.render_cropped_into(
            pts,
            size,
            palette,
            action,
            enabled,
            &mut self.cropped,
            &mut self.codes,
        )?;
        if let Some(rect) = area {
            for (row, pixels) in super::dvd_overlay::rows(size.0, rect)
                .zip(self.cropped.chunks_exact(usize::from(rect.width) * 4))
            {
                self.canvas[row].copy_from_slice(pixels);
            }
        }
        self.bounds = area;
        self.damage = union(previous, area);
        Ok(true)
    }

    /// Native-coordinate composition pixels for caption blending.
    pub fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.canvas
    }

    /// Includes all caption writes, including glyph overhang and backgrounds.
    pub fn include_captions(&mut self, bounds: Option<OverlayRect>) {
        self.bounds = union(self.bounds, bounds);
        self.damage = union(self.damage, bounds);
    }

    /// Pixels and bounds to compare against the retained GPU texture.
    #[must_use]
    pub fn update(&self) -> (&[u8], Option<OverlayRect>) {
        (&self.canvas, self.damage)
    }
}

fn resize(bytes: &mut Vec<u8>, len: usize) -> io::Result<()> {
    bytes
        .try_reserve(len.saturating_sub(bytes.len()))
        .map_err(io::Error::other)?;
    bytes.resize(len, 0);
    Ok(())
}

pub(crate) fn union(a: Option<OverlayRect>, b: Option<OverlayRect>) -> Option<OverlayRect> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let x = a.x.min(b.x);
            let y = a.y.min(b.y);
            Some(OverlayRect {
                x,
                y,
                width: (a.x + a.width).max(b.x + b.width) - x,
                height: (a.y + a.height).max(b.y + b.height) - y,
            })
        }
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(x: u8, y: u8, width: u8, forced: bool) -> Vec<u8> {
        // Independent two-field SPU: white first row, black second row;
        // fade at 1024 ticks, stop at 2048 ticks. Coordinates are below 16.
        vec![
            0,
            44,
            0,
            6,
            (width * 4 + 1) << 4,
            (width * 4 + 2) << 4,
            0,
            0,
            0,
            30,
            u8::from(!forced),
            3,
            0x32,
            0x10,
            4,
            0xff,
            0xff,
            5,
            0,
            x << 4,
            x + width - 1,
            0,
            y << 4,
            y + 1,
            6,
            0,
            4,
            0,
            5,
            0xff,
            0,
            1,
            0,
            38,
            4,
            0x77,
            0x77,
            0xff,
            0,
            2,
            0,
            38,
            2,
            0xff,
        ]
    }

    fn assert_damage(old: &[u8], raster: &SubtitleRaster) {
        let (new, damage) = raster.update();
        for (i, (a, b)) in old
            .as_chunks::<4>()
            .0
            .iter()
            .zip(new.as_chunks::<4>().0)
            .enumerate()
        {
            if a != b {
                let r = damage.expect("every changed pixel has damage");
                let x = i % usize::from(raster.size.0);
                let y = i / usize::from(raster.size.0);
                assert!((usize::from(r.x)..usize::from(r.x + r.width)).contains(&x));
                assert!((usize::from(r.y)..usize::from(r.y + r.height)).contains(&y));
            }
        }
    }

    #[test]
    fn retained_cues_move_shrink_fade_clear_and_recolour() {
        let size = (16, 16);
        let mut raster = SubtitleRaster::default();
        let mut overlays = Overlays::default();
        let mut palette = [0x0010_8080; 16];
        palette[1] = 0x00eb_8080;
        let mut previous = vec![0; 16 * 16 * 4];
        for (start, x, y, width) in [(0, 3, 4, 2), (3000, 8, 9, 1)] {
            overlays.spu.push_back((start, cue(x, y, width, true)));
            for (dt, alpha) in [(0, 255), (1024, 119)] {
                overlays.update(start + dt, 1);
                assert!(
                    raster
                        .render(&mut overlays, start + dt, size, &palette, false, false)
                        .unwrap()
                );
                let mut expected = vec![0; previous.len()];
                if alpha != 0 {
                    for column in x..x + width {
                        let top = (usize::from(y) * 16 + usize::from(column)) * 4;
                        expected[top..top + 4].copy_from_slice(&[254, 254, 254, alpha]);
                        expected[top + 64..top + 68].copy_from_slice(&[0, 0, 0, alpha]);
                    }
                }
                assert_eq!(raster.canvas, expected);
                assert_damage(&previous, &raster);
                previous = expected;
                assert!(
                    !raster
                        .render(&mut overlays, start + dt, size, &palette, false, false)
                        .unwrap()
                );
            }
        }
        overlays.update(5048, 1);
        assert!(
            raster
                .render(&mut overlays, 5048, size, &palette, false, false)
                .unwrap()
        );
        assert!(raster.canvas.iter().all(|&b| b == 0));
        assert_damage(&previous, &raster);
        assert!(
            !raster
                .render(&mut overlays, 5048, size, &palette, false, false)
                .unwrap()
        );
        overlays.spu.push_back((6000, cue(3, 4, 2, false)));
        overlays.update(6000, 1);
        assert!(
            !raster
                .render(&mut overlays, 6000, size, &palette, false, false)
                .unwrap()
        );
        assert!(
            raster
                .render(&mut overlays, 6000, size, &palette, false, true)
                .unwrap()
        );
        let canvas_ptr = raster.canvas.as_ptr();
        let scratch_ptr = raster.cropped.as_ptr();
        palette[1] = 0x0010_8080;
        assert!(
            raster
                .render(&mut overlays, 6000, size, &palette, false, true)
                .unwrap()
        );
        assert_eq!(&raster.canvas[(4 * 16 + 3) * 4..][..4], &[0, 0, 0, 255]);
        assert_eq!(canvas_ptr, raster.canvas.as_ptr());
        assert_eq!(scratch_ptr, raster.cropped.as_ptr());
    }

    #[test]
    fn old_caption_bounds_clear_and_new_pipeline_does_not_reuse_codes() {
        let mut raster = SubtitleRaster::default();
        let mut overlays = Overlays::default();
        let mut palette = [0x0010_8080; 16];
        palette[1] = 0x00eb_8080;
        overlays.spu.push_back((0, cue(3, 4, 2, true)));
        overlays.update(0, 1);
        raster
            .render(&mut overlays, 0, (16, 16), &palette, false, true)
            .unwrap();
        // Caption background above and overlapping the SPU; a glyph overhang
        // must also be included by the caption painter's bounds.
        let caption = OverlayRect {
            x: 2,
            y: 3,
            width: 4,
            height: 2,
        };
        for row in super::super::dvd_overlay::rows(16, caption) {
            raster.pixels_mut()[row].fill(99);
        }
        raster.include_captions(Some(caption));
        let old = raster.canvas.clone();
        overlays.invalidate();
        raster
            .render(&mut overlays, 0, (16, 16), &palette, false, true)
            .unwrap();
        assert_damage(&old, &raster);
        assert_eq!(&raster.canvas[(3 * 16 + 2) * 4..][..4], &[0; 4]);
        assert_eq!(
            &raster.canvas[(4 * 16 + 3) * 4..][..4],
            &[254, 254, 254, 255]
        );

        overlays = Overlays::default();
        raster.reset_pipeline();
        let mut new = cue(3, 4, 2, true);
        new.swap(4, 5); // Same revision and geometry; different bitmap.
        overlays.spu.push_back((0, new));
        overlays.update(0, 1);
        raster
            .render(&mut overlays, 0, (16, 16), &palette, false, true)
            .unwrap();
        assert_eq!(&raster.canvas[(4 * 16 + 3) * 4..][..4], &[0, 0, 0, 255]);
        raster
            .render(&mut overlays, 0, (20, 16), &palette, false, true)
            .unwrap();
        assert_eq!(raster.canvas.len(), 20 * 16 * 4);
        assert_eq!(
            &raster.canvas[(5 * 20 + 3) * 4..][..4],
            &[254, 254, 254, 255]
        );
    }
}
