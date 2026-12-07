//! A retained RGBA texture in DVD picture coordinates.
use super::{VideoSinkError, WindowDisplay, rgba_texture};
use dvd_p4_companion_protocol::overlay::OverlayRect;
use dvd_p4_player_core::presentation::VideoConfig;
use glium::texture::{ClientFormat, RawImage2d, Texture2d};
use std::{borrow::Cow, ops::Range};

pub(super) struct OverlayTexture {
    pub texture: Texture2d,
    size: (u16, u16),
    uploaded: Vec<u8>,
    scratch: Vec<u8>,
}

impl OverlayTexture {
    pub fn new(display: &WindowDisplay, config: VideoConfig) -> Result<Self, VideoSinkError> {
        let uploaded = vec![0; usize::from(config.width) * usize::from(config.height) * 4];
        Ok(Self {
            texture: rgba_texture(display, config, &uploaded)?,
            size: (config.width, config.height),
            uploaded,
            scratch: Vec::new(),
        })
    }

    pub fn update(&mut self, pixels: &[u8]) -> Result<usize, VideoSinkError> {
        self.update_region(
            pixels,
            Some(OverlayRect {
                x: 0,
                y: 0,
                width: self.size.0,
                height: self.size.1,
            }),
        )
    }

    pub fn update_region(
        &mut self,
        pixels: &[u8],
        damage: Option<OverlayRect>,
    ) -> Result<usize, VideoSinkError> {
        if pixels.len() != self.uploaded.len() {
            return Err(VideoSinkError::InvalidConfiguration);
        }
        let Some(damage) = damage else {
            return Ok(0);
        };
        if !damage.fits(self.size.0, self.size.1) {
            return Err(VideoSinkError::InvalidConfiguration);
        }
        let Some(rect) = changed_bounds(self.size, &self.uploaded, pixels, damage) else {
            return Ok(0);
        };
        let bytes = packed(&mut self.scratch, pixels, self.size.0, rect);
        // The original RawImage2d maps the first canvas row to texture row zero.
        let priority = crate::realtime::PresentationGuard::enter();
        self.texture.write(
            glium::Rect {
                left: u32::from(rect.x),
                bottom: u32::from(rect.y),
                width: u32::from(rect.width),
                height: u32::from(rect.height),
            },
            RawImage2d {
                data: Cow::Borrowed(bytes),
                width: u32::from(rect.width),
                height: u32::from(rect.height),
                format: ClientFormat::U8U8U8U8,
            },
        );
        drop(priority);
        for row in rows(self.size.0, rect) {
            self.uploaded[row.clone()].copy_from_slice(&pixels[row]);
        }
        Ok(rect.byte_len())
    }
}

fn changed_bounds(
    (width, height): (u16, u16),
    old: &[u8],
    new: &[u8],
    damage: OverlayRect,
) -> Option<OverlayRect> {
    let (mut left, mut right, mut top, mut bottom) = (width, 0, height, 0);
    for (y, row) in (damage.y..damage.y + damage.height).zip(rows(width, damage)) {
        let (a, b) = (&old[row.clone()], &new[row]);
        if a == b {
            continue;
        }
        let mut changes = (damage.x..damage.x + damage.width)
            .zip(a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0))
            .filter_map(|(x, (a, b))| (a != b).then_some(x));
        if let Some(first) = changes.next() {
            left = left.min(first);
            right = right.max(changes.next_back().unwrap_or(first));
            top = top.min(y);
            bottom = y;
        }
    }
    (left < width).then(|| OverlayRect {
        x: left,
        y: top,
        width: right - left + 1,
        height: bottom - top + 1,
    })
}

pub(super) fn rows(width: u16, rect: OverlayRect) -> impl Iterator<Item = Range<usize>> {
    (rect.y..rect.y + rect.height).map(move |y| {
        let start = (usize::from(y) * usize::from(width) + usize::from(rect.x)) * 4;
        start..start + usize::from(rect.width) * 4
    })
}

fn packed<'a>(
    scratch: &'a mut Vec<u8>,
    pixels: &'a [u8],
    width: u16,
    rect: OverlayRect,
) -> &'a [u8] {
    let start = (usize::from(rect.y) * usize::from(width) + usize::from(rect.x)) * 4;
    if rect.width == width || rect.height == 1 {
        return &pixels[start..start + rect.byte_len()];
    }
    scratch.clear();
    scratch.reserve(rect.byte_len());
    for row in rows(width, rect) {
        scratch.extend_from_slice(&pixels[row]);
    }
    scratch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_damage_compares_native_coordinates_and_packs_only_changes() {
        let size = (6, 5);
        let damage = OverlayRect {
            x: 2,
            y: 1,
            width: 3,
            height: 3,
        };
        let mut old = vec![0; 120];
        let mut new = vec![0; 120];
        // Clear an old cue at (2,1); place its replacement at (4,3).
        old[(6 + 2) * 4..][..4].copy_from_slice(&[5; 4]);
        new[(3 * 6 + 4) * 4..][..4].copy_from_slice(&[9; 4]);
        let rect = changed_bounds(size, &old, &new, damage).unwrap();
        assert_eq!(rect, damage);
        let mut scratch = Vec::new();
        let packed = packed(&mut scratch, &new, 6, rect);
        for (row, src) in rows(6, rect).zip(packed.as_chunks::<12>().0) {
            old[row].copy_from_slice(src);
        }
        assert_eq!(old, new);
        // An equal region does not scan an unrelated pixel outside it.
        new[0] = 42;
        assert_eq!(changed_bounds(size, &old, &new, damage), None);
    }

    #[test]
    fn move_recolour_and_clear_reconstruct_the_canvas() {
        let size = (6, 5);
        let full = OverlayRect {
            x: 0,
            y: 0,
            width: 6,
            height: 5,
        };
        let mut current = vec![0_u8; 120];
        let mut scratch = Vec::new();
        for (points, expected) in [
            (vec![(2, 1, 0), (3, 2, 9)], [2, 1, 2, 2]),
            (vec![(2, 1, 7), (3, 2, 9)], [2, 1, 1, 1]),
            (vec![(5, 4, 3)], [2, 1, 4, 4]),
            (vec![], [5, 4, 1, 1]),
            (vec![(0, 2, 5), (5, 3, 8)], [0, 2, 6, 2]),
        ] {
            let mut next = vec![0; current.len()];
            for (x, y, c) in points {
                let i = (y * 6 + x) * 4;
                next[i..i + 4].copy_from_slice(&[c, 0, 0, 255]);
            }
            let rect = changed_bounds(size, &current, &next, full).unwrap();
            assert_eq!([rect.x, rect.y, rect.width, rect.height], expected);
            let bytes = packed(&mut scratch, &next, 6, rect);
            for (j, row) in bytes.chunks_exact(usize::from(rect.width) * 4).enumerate() {
                let i = ((usize::from(rect.y) + j) * 6 + usize::from(rect.x)) * 4;
                current[i..i + row.len()].copy_from_slice(row);
            }
            assert_eq!(current, next);
            assert_eq!(changed_bounds(size, &current, &next, full), None);
        }
    }
}
