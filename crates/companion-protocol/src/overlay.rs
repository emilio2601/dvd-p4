//! Picture-local rectangle for packed RGBA transport.

use crate::{PayloadCodec, ProtocolError, exact_len, get_u16, put_u16};

/// A nonempty rectangle in native video coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl OverlayRect {
    /// Tests the rectangle against its picture dimensions.
    #[must_use]
    pub fn fits(self, width: u16, height: u16) -> bool {
        self.width != 0
            && self.height != 0
            && u32::from(self.x) + u32::from(self.width) <= u32::from(width)
            && u32::from(self.y) + u32::from(self.height) <= u32::from(height)
    }

    /// Number of bytes in the packed rectangle.
    #[must_use]
    pub fn byte_len(self) -> usize {
        usize::from(self.width) * usize::from(self.height) * 4
    }

    /// Finds the bounds of nontransparent pixels in a complete RGBA canvas.
    ///
    /// # Errors
    /// Rejects dimensions that do not match the canvas.
    pub fn bounds(rgba: &[u8], width: u16, height: u16) -> Result<Option<Self>, ProtocolError> {
        if width == 0
            || height == 0
            || usize::from(width)
                .checked_mul(usize::from(height))
                .and_then(|n| n.checked_mul(4))
                != Some(rgba.len())
        {
            return Err(ProtocolError::InvalidValue("overlay canvas"));
        }
        let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
        for (y, row) in (0..height).zip(rgba.chunks_exact(usize::from(width) * 4)) {
            for (x, pixel) in (0..width).zip(row.as_chunks::<4>().0) {
                if pixel[3] != 0 {
                    left = left.min(x);
                    top = top.min(y);
                    right = right.max(x + 1);
                    bottom = bottom.max(y + 1);
                }
            }
        }
        Ok((left < right).then_some(Self {
            x: left,
            y: top,
            width: right.saturating_sub(left),
            height: bottom.saturating_sub(top),
        }))
    }
}

impl PayloadCodec for OverlayRect {
    type Encoded = [u8; 8];
    const LEN: usize = 8;

    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 8];
        for (offset, value) in [(0, self.x), (2, self.y), (4, self.width), (6, self.height)] {
            put_u16(&mut bytes, offset, value);
        }
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        let result = Self {
            x: get_u16(bytes, 0),
            y: get_u16(bytes, 2),
            width: get_u16(bytes, 4),
            height: get_u16(bytes, 6),
        };
        if result.width == 0 || result.height == 0 {
            return Err(ProtocolError::InvalidValue("empty overlay rectangle"));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_ignore_rgb_when_alpha_is_zero() {
        let mut canvas = [127; 80];
        for alpha in canvas.iter_mut().skip(3).step_by(4) {
            *alpha = 0;
        }
        assert_eq!(OverlayRect::bounds(&canvas, 5, 4), Ok(None));
        canvas[27] = 1; // (1, 1)
        canvas[75] = 255; // (3, 3)
        let rect = OverlayRect::bounds(&canvas, 5, 4).unwrap().unwrap();
        assert_eq!(rect.encode(), [1, 0, 1, 0, 3, 0, 3, 0]);
        assert_eq!(rect.byte_len(), 36);
        assert!(rect.fits(5, 4));
        assert!(!rect.fits(3, 4));
        assert_eq!(OverlayRect::decode(&rect.encode()), Ok(rect));
        assert!(OverlayRect::decode(&[0; 8]).is_err());
        assert!(OverlayRect::bounds(&canvas[..79], 5, 4).is_err());
        assert!(
            !OverlayRect {
                x: u16::MAX,
                y: 0,
                width: 2,
                height: 1
            }
            .fits(u16::MAX, 1)
        );
    }
}
