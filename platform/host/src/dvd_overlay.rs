//! Platform-owned queues and pixels for portable DVD overlay decoders.
use dvd_p4_dvd_menu::{
    nav::{Highlights, Nav},
    spu::{MAX_BYTES, Unit},
};
use std::{collections::VecDeque, io};
fn invalid(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("DVD overlay {e:?}"))
}
#[derive(Default)]
pub(crate) struct Assembly {
    bytes: Vec<u8>,
    pts: Option<u64>,
}
impl Assembly {
    pub fn push(
        &mut self,
        pts: Option<u64>,
        mut bytes: &[u8],
        mut emit: impl FnMut(u64, Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        while !bytes.is_empty() {
            if self.bytes.is_empty() {
                self.pts = Some(pts.ok_or_else(|| invalid("SPU has no timestamp"))?);
            }
            let target = if self.bytes.len() < 2 {
                2
            } else {
                usize::from(u16::from_be_bytes([self.bytes[0], self.bytes[1]]))
            };
            if !(2..=MAX_BYTES).contains(&target) || target < self.bytes.len() {
                return Err(invalid("SPU length"));
            }
            let count = (target - self.bytes.len()).min(bytes.len());
            self.bytes.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            if target > 2 && self.bytes.len() == target {
                Unit::parse(&self.bytes).map_err(invalid)?;
                emit(
                    self.pts.take().ok_or_else(|| invalid("SPU timestamp"))?,
                    std::mem::take(&mut self.bytes),
                )?;
            }
            if target == 2
                && self.bytes.len() == 2
                && u16::from_be_bytes([self.bytes[0], self.bytes[1]]) < 4
            {
                return Err(invalid("SPU length"));
            }
        }
        Ok(())
    }
    pub fn finish(&self) -> io::Result<()> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(invalid("truncated SPU"))
        }
    }
}
type RenderKey = (
    u64,
    Option<dvd_p4_dvd_menu::spu::State>,
    u8,
    bool,
    bool,
    bool,
    (u16, u16),
);
#[derive(Default)]
pub(crate) struct Overlays {
    pub nav: VecDeque<Nav>,
    pub spu: VecDeque<(u64, Vec<u8>)>,
    pub highlights: Option<Highlights>,
    pub selected: u8,
    current: Option<(u64, Vec<u8>)>,
    revision: u64,
    forced_fired: bool,
    last_key: Option<RenderKey>,
}
impl Overlays {
    pub fn invalidate(&mut self) {
        self.last_key = None;
    }
    pub fn update(&mut self, pts: u64, preferred: u8) -> Option<[u8; 8]> {
        while self.nav.front().is_some_and(|n| u64::from(n.start) <= pts) {
            let nav = self.nav.pop_front()?;
            let h = nav.highlights;
            self.revision = self.revision.wrapping_add(1);
            if h.status == 2 {
                if let Some(old) = &mut self.highlights {
                    old.prohibited = h.prohibited;
                }
            } else if h.status == 3 {
                if let Some(old) = &mut self.highlights {
                    for (a, b) in old.buttons.iter_mut().zip(h.buttons) {
                        a.command = b.command;
                    }
                    old.prohibited = h.prohibited;
                }
            } else {
                let chosen = if h.forced_select != 0 {
                    h.forced_select
                } else if h.button(preferred).is_some() {
                    preferred
                } else if h.button(self.selected).is_some() {
                    self.selected
                } else {
                    1
                };
                self.selected = chosen;
                self.forced_fired = false;
                self.highlights = Some(h);
            }
        }
        while self.spu.front().is_some_and(|(start, _)| *start <= pts) {
            self.current = self.spu.pop_front();
            self.revision = self.revision.wrapping_add(1);
        }
        if !self.forced_fired
            && let Some(h) = self.highlights.as_ref().filter(|h| h.active(pts))
            && h.forced_action != 0
        {
            self.forced_fired = true;
            self.selected = h.forced_action;
            return h.button(h.forced_action).map(|b| b.command);
        }
        None
    }
    pub fn active(&self, pts: u64) -> Option<&Highlights> {
        self.highlights.as_ref().filter(|h| {
            h.active(pts) && (h.selection_end == u32::MAX || pts < u64::from(h.selection_end))
        })
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Masked words and clamped RGB bytes.
    pub fn render(
        &mut self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
    ) -> io::Result<Option<Vec<u8>>> {
        let state = self
            .current
            .as_ref()
            .map(|(start, bytes)| {
                Unit::parse(bytes).and_then(|unit| unit.state(pts.saturating_sub(*start)))
            })
            .transpose()
            .map_err(invalid)?;
        let key = (
            self.revision,
            state,
            self.selected,
            action,
            self.highlights.as_ref().is_some_and(|h| h.active(pts)),
            enabled,
            size,
        );
        if self.last_key == Some(key) {
            return Ok(None);
        }
        let mut rgba = vec![0; usize::from(size.0) * usize::from(size.1) * 4];
        if let Some((start, bytes)) = &self.current {
            let unit = Unit::parse(bytes).map_err(invalid)?;
            let state = unit.state(pts.saturating_sub(*start)).map_err(invalid)?;
            if state.visible && (enabled || state.forced) {
                if state.area.right >= size.0 || state.area.bottom >= size.1 {
                    return Err(invalid("SPU exceeds video dimensions"));
                }
                let mut codes = vec![0; 720 * 576];
                let count = unit.pixels(state, &mut codes).map_err(invalid)?;
                let width = usize::from(state.area.right - state.area.left) + 1;
                let highlight = self
                    .highlights
                    .as_ref()
                    .filter(|h| h.active(pts))
                    .and_then(|h| {
                        h.button(self.selected)
                            .filter(|b| b.colour != 0)
                            .map(|b| (b, h.colours[usize::from(b.colour - 1)][usize::from(action)]))
                    });
                for (i, &code) in codes[..count].iter().enumerate() {
                    let x = usize::from(state.area.left) + i % width;
                    let y = usize::from(state.area.top) + i / width;
                    let (colours, alpha) = highlight
                        .filter(|(b, _)| {
                            x >= usize::from(b.bounds.left)
                                && x <= usize::from(b.bounds.right)
                                && y >= usize::from(b.bounds.top)
                                && y <= usize::from(b.bounds.bottom)
                        })
                        .map_or((state.colours, state.alpha), |(_, v)| {
                            ((v >> 16) as u16, v as u16)
                        });
                    let index = usize::from((colours >> (code * 4)) & 15);
                    let a = ((alpha >> (code * 4)) & 15) as u8 * 17;
                    let p = palette[index];
                    let luma = f64::from((p >> 16) & 255) - 16.0;
                    let cr = f64::from((p >> 8) & 255) - 128.0;
                    let cb = f64::from(p & 255) - 128.0;
                    let rgb = [
                        1.164_383 * luma + 1.596_027 * cr,
                        1.164_383 * luma - 0.391_762 * cb - 0.812_968 * cr,
                        1.164_383 * luma + 2.017_232 * cb,
                    ];
                    let at = (y * usize::from(size.0) + x) * 4;
                    for c in 0..3 {
                        rgba[at + c] = rgb[c].clamp(0.0, 255.0) as u8;
                    }
                    rgba[at + 3] = a;
                }
            }
        }
        self.last_key = Some(key);
        Ok(Some(rgba))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subtitle_visibility_timing_and_cached_toggle() {
        // Independent two-field SPU: start at zero, stop at 1024 ticks.
        let mut bytes = vec![
            0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 1, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0,
            0, 1, 6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
        ];
        let mut overlays = Overlays::default();
        overlays.spu.push_back((90_000, bytes.clone()));
        let visible = |pixels: Vec<u8>| pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
        overlays.update(89_999, 1);
        assert!(!visible(
            overlays
                .render(89_999, (2, 2), &[0; 16], false, true)
                .unwrap()
                .unwrap()
        ));
        overlays.update(90_000, 1);
        assert!(visible(
            overlays
                .render(90_000, (2, 2), &[0; 16], false, true)
                .unwrap()
                .unwrap()
        ));
        assert!(!visible(
            overlays
                .render(90_000, (2, 2), &[0; 16], false, false)
                .unwrap()
                .unwrap()
        ));
        assert!(visible(
            overlays
                .render(90_000, (2, 2), &[0; 16], false, true)
                .unwrap()
                .unwrap()
        ));
        assert!(!visible(
            overlays
                .render(91_024, (2, 2), &[0; 16], false, true)
                .unwrap()
                .unwrap()
        ));
        bytes[10] = 0; // Forced start, not normal start.
        overlays.spu.push_back((92_000, bytes));
        overlays.update(92_000, 1);
        assert!(visible(
            overlays
                .render(92_000, (2, 2), &[0; 16], false, false)
                .unwrap()
                .unwrap()
        ));
        assert!(!visible(
            overlays
                .render(93_024, (2, 2), &[0; 16], false, false)
                .unwrap()
                .unwrap()
        ));
        let mut cleared = Overlays::default();
        assert!(!visible(
            cleared
                .render(92_000, (2, 2), &[0; 16], false, true)
                .unwrap()
                .unwrap()
        ));
    }
    #[test]
    fn assembly_preserves_first_pts_across_every_split() {
        let bytes = [0, 10, 0, 4, 0, 0, 0, 4, 1, 255];
        for split in 1..bytes.len() {
            let mut assembly = Assembly::default();
            let mut output = Vec::new();
            assembly
                .push(Some(90000), &bytes[..split], |t, b| {
                    output.push((t, b));
                    Ok(())
                })
                .unwrap();
            assert!(assembly.finish().is_err());
            assembly
                .push(None, &bytes[split..], |t, b| {
                    output.push((t, b));
                    Ok(())
                })
                .unwrap();
            assembly.finish().unwrap();
            assert_eq!(output, [(90000, bytes.to_vec())]);
        }
        assert!(
            Assembly::default()
                .push(Some(0), &[0, 2], |_, _| Ok(()))
                .is_err()
        );
        assert!(
            Assembly::default()
                .push(None, &bytes, |_, _| Ok(()))
                .is_err()
        );
    }
    #[test]
    fn forced_actions_wait_for_highlight_time_and_fire_once() {
        let mut bytes = [0; 979];
        bytes[0x61] = 1;
        bytes[0x6e] = 0x10;
        bytes[0x71] = 1;
        bytes[0x75] = 1;
        bytes[0x62..0x66].copy_from_slice(&90000_u32.to_be_bytes());
        bytes[0x66..0x6e].fill(255);
        bytes[0x98..0xa0].copy_from_slice(&[0x30, 1, 0, 0, 0, 0, 0, 0]);
        let h = Highlights::parse(&bytes).unwrap();
        let mut overlays = Overlays::default();
        overlays.nav.push_back(Nav {
            sector: 0,
            end_sector: 1,
            vob: 1,
            cell: 1,
            start: 45000,
            end: 180_000,
            highlights: h,
        });
        assert_eq!(overlays.update(45000, 1), None);
        assert_eq!(overlays.update(90000, 1), Some([0x30, 1, 0, 0, 0, 0, 0, 0]));
        assert_eq!(overlays.update(90001, 1), None);
    }
}
