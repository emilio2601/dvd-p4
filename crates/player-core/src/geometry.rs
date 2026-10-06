//! Native DVD presentation in physical framebuffer pixels.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    source_width: u16,
    source_height: u16,
}
impl Viewport {
    /// Fits the display aspect into the framebuffer. Source samples need not be square.
    #[must_use]
    pub fn fit(source: (u16, u16), aspect: (u16, u16), framebuffer: (u32, u32)) -> Option<Self> {
        Self::fit_with_pixel_aspect(source, aspect, framebuffer, (1, 1))
    }

    /// Fits the source display aspect into pixels with the given width/height ratio.
    /// Output pixel aspect is separate from the source display aspect.
    #[must_use]
    pub fn fit_with_pixel_aspect(
        source: (u16, u16),
        aspect: (u16, u16),
        framebuffer: (u32, u32),
        pixel_aspect: (u32, u32),
    ) -> Option<Self> {
        if source.0 == 0
            || source.1 == 0
            || aspect.0 == 0
            || aspect.1 == 0
            || framebuffer.0 == 0
            || framebuffer.1 == 0
            || pixel_aspect.0 == 0
            || pixel_aspect.1 == 0
        {
            return None;
        }
        let fw = f64::from(framebuffer.0);
        let fh = f64::from(framebuffer.1);
        let ratio = f64::from(aspect.0) / f64::from(aspect.1) * f64::from(pixel_aspect.1)
            / f64::from(pixel_aspect.0);
        let width = fw.min(fh * ratio);
        let height = width / ratio;
        Some(Self {
            x: (fw - width) / 2.0,
            y: (fh - height) / 2.0,
            width,
            height,
            source_width: source.0,
            source_height: source.1,
        })
    }
    /// Aligns vertical bounds to pairs of physical rows for interlaced scanout.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Fitted bounds are finite, nonnegative framebuffer coordinates.
    pub fn field_aligned(mut self) -> Self {
        let height = f64::from((self.height as u32) & !1);
        self.y = f64::from(((self.y + (self.height - height) / 2.0) as u32) & !1);
        self.height = height;
        self
    }

    /// Maps physical mouse coordinates into DVD sample coordinates. Bars are excluded.
    #[must_use]
    pub fn source_point(self, x: f64, y: f64) -> Option<(f64, f64)> {
        if !x.is_finite()
            || !y.is_finite()
            || x < self.x
            || y < self.y
            || x >= self.x + self.width
            || y >= self.y + self.height
        {
            return None;
        }
        Some((
            (x - self.x) * f64::from(self.source_width) / self.width,
            (y - self.y) * f64::from(self.source_height) / self.height,
        ))
    }
    #[must_use]
    pub fn window_point(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.x + x * self.width / f64::from(self.source_width),
            self.y + y * self.height / f64::from(self.source_height),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn composite_fit_and_pointer_mapping_use_output_pixel_aspect() {
        for (framebuffer, pixel_aspect) in [((720, 480), (8, 9)), ((720, 576), (16, 15))] {
            let full =
                Viewport::fit_with_pixel_aspect((720, 480), (4, 3), framebuffer, pixel_aspect)
                    .unwrap();
            assert!(full.x.abs() < 1e-9 && full.y.abs() < 1e-9);
            assert!((full.width - 720.0).abs() < 1e-9);
            assert!((full.height - f64::from(framebuffer.1)).abs() < 1e-9);
            let wide =
                Viewport::fit_with_pixel_aspect((720, 480), (16, 9), framebuffer, pixel_aspect)
                    .unwrap();
            assert!((wide.width - 720.0).abs() < 1e-9);
            assert!((wide.height - f64::from(framebuffer.1) * 0.75).abs() < 1e-9);
            for source in [(0.0, 0.0), (360.0, 240.0), (719.0, 479.0)] {
                let point = wide.window_point(source.0, source.1);
                let mapped = wide.source_point(point.0, point.1).unwrap();
                assert!((mapped.0 - source.0).abs() < 1e-9);
                assert!((mapped.1 - source.1).abs() < 1e-9);
            }
            assert!(wide.source_point(360.0, wide.y - 1.0).is_none());
        }
        for pixel_aspect in [(0, 1), (1, 0)] {
            assert!(
                Viewport::fit_with_pixel_aspect((720, 480), (4, 3), (720, 480), pixel_aspect,)
                    .is_none()
            );
        }
    }
    #[test]
    fn anamorphic_edges_and_inverse_agree_after_resize() {
        for frame in [(1920, 1080), (800, 600), (600, 800), (3840, 2160)] {
            let v = Viewport::fit((720, 480), (16, 9), frame).unwrap();
            for (x, y) in [(0.0, 0.0), (360.0, 240.0), (719.0, 479.0)] {
                let (wx, wy) = v.window_point(x, y);
                let (sx, sy) = v.source_point(wx, wy).unwrap();
                assert!((sx - x).abs() < 1e-8 && (sy - y).abs() < 1e-8);
            }
            assert!(v.source_point(v.x + v.width, v.y).is_none());
            assert!(v.source_point(f64::NAN, 0.0).is_none());
        }
        let v = Viewport::fit((720, 480), (16, 9), (800, 600)).unwrap();
        assert_eq!((v.x, v.y, v.width, v.height), (0.0, 75.0, 800.0, 450.0));
        assert!(v.source_point(400.0, 74.0).is_none());
        assert!(Viewport::fit((720, 480), (16, 9), (0, 0)).is_none());
    }
}
