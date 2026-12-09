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
pub struct Assembly {
    bytes: Vec<u8>,
    pts: Option<u64>,
}
impl Assembly {
    /// Assembles complete, timestamped SPU units.
    /// # Errors
    /// Rejects missing timestamps, invalid lengths, malformed units, or delivery failure.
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
    /// Checks that no partial unit remains.
    /// # Errors
    /// Rejects a truncated SPU.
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
    [u32; 16],
);
#[derive(Default)]
pub struct Overlays {
    pub nav: VecDeque<Nav>,
    pub spu: VecDeque<(u64, Vec<u8>)>,
    pub highlights: Option<Highlights>,
    pub selected: u8,
    current: Option<(u64, Vec<u8>)>,
    resets: VecDeque<(u64, usize, usize)>,
    revision: u64,
    forced_fired: bool,
    last_key: Option<RenderKey>,
}
/// Caller-owned decoded SPU codes. Keep this storage for one overlay pipeline.
/// Call `invalidate` before using the storage with a new pipeline.
pub struct SpuCodeCache<B> {
    storage: B,
    key: Option<(u64, dvd_p4_dvd_menu::nav::Rect, [u16; 2])>,
}
impl<B> SpuCodeCache<B> {
    pub const fn new(storage: B) -> Self {
        Self { storage, key: None }
    }
    pub fn invalidate(&mut self) {
        self.key = None;
    }
}

/// Native DVD menu directions, in authored neighbour order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Input after a platform maps keys or pointer coordinates to DVD space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MenuInput {
    Move(MenuDirection),
    Activate,
    Select {
        button: u8,
        activate: bool,
    },
    /// A user number. The current menu supplies its offset and numeric limit.
    Numeric {
        number: u16,
        activate: bool,
    },
    Point {
        x: f64,
        y: f64,
        activate: bool,
    },
}

/// Presentation state relevant to authored button input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MenuInputContext {
    pub pts_90khz: u64,
    pub pgc_prohibited: u32,
    pub paused: bool,
    pub action_pending: bool,
}

/// Applied highlight selection and optional authored action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MenuSelection {
    pub button: u8,
    pub action: Option<[u8; 8]>,
}

/// Platforms show the activation highlight before they execute its command.
pub const BUTTON_ACTION_DELAY_MS: u64 = 120;

impl Overlays {
    fn highlight_appearance(&self, pts: u64) -> Option<(dvd_p4_dvd_menu::nav::Rect, [u32; 2])> {
        let highlight = self.highlights.as_ref().filter(|h| h.active(pts))?;
        let button = highlight
            .button(self.selected)
            .filter(|button| button.colour != 0)?;
        Some((
            button.bounds,
            highlight.colours[usize::from(button.colour - 1)],
        ))
    }
    /// Applies authored neighbour, hit-test, activation, and UOP rules.
    /// Returns no selection while paused, while an action is pending, outside
    /// the highlight interval, or when button selection is prohibited.
    pub fn input(&mut self, context: MenuInputContext, input: MenuInput) -> Option<MenuSelection> {
        if context.paused || context.action_pending {
            return None;
        }
        let highlights = self.active(context.pts_90khz)?;
        if (highlights.prohibited | context.pgc_prohibited) & (1 << 17) != 0 {
            return None;
        }
        let (button, activate) = match input {
            MenuInput::Move(direction) => {
                let index = match direction {
                    MenuDirection::Up => 0,
                    MenuDirection::Down => 1,
                    MenuDirection::Left => 2,
                    MenuDirection::Right => 3,
                };
                (highlights.button(self.selected)?.neighbours[index], false)
            }
            MenuInput::Activate => (self.selected, true),
            MenuInput::Select { button, activate } => (button, activate),
            MenuInput::Numeric { number, activate } => {
                (highlights.numeric_button(number)?, activate)
            }
            MenuInput::Point { x, y, activate } => (highlights.hit(x, y)?, activate),
        };
        let target = highlights.button(button)?;
        let action =
            (activate || self.selected != button && target.auto_action).then_some(target.command);
        self.selected = button;
        Some(MenuSelection { button, action })
    }

    pub fn invalidate(&mut self) {
        self.last_key = None;
    }
    /// Reports whether composition changed without allocating a canvas.
    /// # Errors
    /// Rejects invalid dimensions or malformed control sequences.
    pub fn needs_render(
        &self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
    ) -> io::Result<bool> {
        Ok(self.last_key != Some(self.render_key(pts, size, palette, action, enabled)?))
    }
    fn pop_nav(&mut self) -> Option<Nav> {
        let nav = self.nav.pop_front()?;
        for (_, count, _) in &mut self.resets {
            *count = count.saturating_sub(1);
        }
        Some(nav)
    }
    fn pop_spu(&mut self) -> Option<(u64, Vec<u8>)> {
        let spu = self.spu.pop_front()?;
        for (_, _, count) in &mut self.resets {
            *count = count.saturating_sub(1);
        }
        Some(spu)
    }
    /// Clears the old clock segment when presentation reaches this boundary.
    /// New-segment NAV and SPU may already be queued by the decoder.
    pub fn reset_at(&mut self, pts: u64) {
        self.resets.push_back((pts, self.nav.len(), self.spu.len()));
    }
    pub fn update(&mut self, pts: u64, preferred: u8) -> Option<[u8; 8]> {
        while self.resets.front().is_some_and(|(at, _, _)| *at <= pts) {
            let (_, navs, spus) = self.resets.pop_front()?;
            for _ in 0..navs {
                self.pop_nav();
            }
            for _ in 0..spus {
                self.pop_spu();
            }
            self.current = None;
            self.highlights = None;
            self.forced_fired = false;
            self.revision = self.revision.wrapping_add(1);
            self.invalidate();
        }
        while self.nav.front().is_some_and(|n| u64::from(n.start) <= pts)
            && self.resets.front().is_none_or(|(_, count, _)| *count != 0)
        {
            let next = self.nav.front()?;
            if next.highlights.status < 2
                && let Some(command) = self.take_forced_action(u64::from(next.start))
            {
                return Some(command);
            }
            let nav = self.pop_nav()?;
            let h = nav.highlights;
            let previous_appearance = self.highlight_appearance(pts);
            let previous_selection = self.selected;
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
            if self.highlight_appearance(pts) != previous_appearance
                || self.selected != previous_selection
            {
                self.revision = self.revision.wrapping_add(1);
            }
        }
        while self.spu.front().is_some_and(|(start, _)| *start <= pts)
            && self.resets.front().is_none_or(|(_, _, count)| *count != 0)
        {
            let next = self.pop_spu();
            let same_unit = self.current.as_ref().map(|(_, bytes)| bytes.as_slice())
                == next.as_ref().map(|(_, bytes)| bytes.as_slice());
            self.current = next;
            if !same_unit {
                self.revision = self.revision.wrapping_add(1);
            }
        }
        self.take_forced_action(pts)
    }

    fn take_forced_action(&mut self, pts: u64) -> Option<[u8; 8]> {
        let h = self.highlights.as_ref()?;
        if self.forced_fired
            || h.status == 0
            || h.selection_end == u32::MAX
            || !(h.start..=h.end).contains(&h.selection_end)
            || pts < u64::from(h.selection_end)
        {
            return None;
        }
        let button = if h.forced_action == Highlights::CURRENT_BUTTON {
            self.selected
        } else {
            h.forced_action
        };
        let command = h.button(button)?.command;
        self.forced_fired = true;
        self.selected = button;
        Some(command)
    }
    #[must_use]
    pub fn active(&self, pts: u64) -> Option<&Highlights> {
        self.highlights.as_ref().filter(|h| {
            h.active(pts) && (h.selection_end == u32::MAX || pts < u64::from(h.selection_end))
        })
    }
    fn render_key(
        &self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
    ) -> io::Result<RenderKey> {
        if size.0 == 0 || size.1 == 0 || size.0 > 720 || size.1 > 576 {
            return Err(invalid("video dimensions"));
        }
        let state = self
            .current
            .as_ref()
            .map(|(start, bytes)| {
                Unit::parse(bytes).and_then(|unit| unit.state(pts.saturating_sub(*start)))
            })
            .transpose()
            .map_err(invalid)?;
        // Without a visible SPU the DVD canvas is transparent. NAV input
        // and VM actions still use the current selection and highlight data.
        if state.is_none_or(|s| !s.visible || !(enabled || s.forced)) {
            return Ok((0, None, 0, false, false, false, size, [0; 16]));
        }
        Ok((
            self.revision,
            state,
            self.selected,
            action,
            self.highlights.as_ref().is_some_and(|h| h.active(pts)),
            enabled,
            size,
            *palette,
        ))
    }

    /// Renders changed overlays into an owned native-coordinate RGBA canvas.
    /// # Errors
    /// Rejects invalid dimensions, malformed SPU data, or allocation failure.
    pub fn render(
        &mut self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
    ) -> io::Result<Option<Vec<u8>>> {
        let key = self.render_key(pts, size, palette, action, enabled)?;
        if self.last_key == Some(key) {
            return Ok(None);
        }
        let mut rgba = Vec::new();
        let count = usize::from(size.0) * usize::from(size.1) * 4;
        rgba.try_reserve_exact(count).map_err(invalid)?;
        rgba.resize(count, 0);
        if key.1.is_some() {
            let mut codes = Vec::new();
            codes.try_reserve_exact(720 * 576).map_err(invalid)?;
            codes.resize(720 * 576, 0);
            self.draw(
                pts,
                key,
                (0, 0),
                usize::from(size.0),
                &mut rgba,
                &mut SpuCodeCache::new(codes),
            )?;
        }
        self.last_key = Some(key);
        Ok(Some(rgba))
    }

    /// Renders into platform storage without allocation. Returns false when
    /// the canvas is unchanged. The code buffer holds at least 720 x 576 bytes.
    /// # Errors
    /// Rejects invalid dimensions, buffer lengths, or malformed SPU data.
    #[allow(
        clippy::too_many_arguments,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn render_into(
        &mut self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
        rgba: &mut [u8],
        codes: &mut [u8],
    ) -> io::Result<bool> {
        let key = self.render_key(pts, size, palette, action, enabled)?;
        if rgba.len() != usize::from(size.0) * usize::from(size.1) * 4 || codes.len() < 720 * 576 {
            return Err(invalid("overlay buffer length"));
        }
        if self.last_key == Some(key) {
            return Ok(false);
        }
        rgba.fill(0);
        let mut cache = SpuCodeCache::new(codes);
        self.draw(pts, key, (0, 0), usize::from(size.0), rgba, &mut cache)?;
        self.last_key = Some(key);
        Ok(true)
    }
    /// Returns the authored rectangle in native video coordinates.
    /// # Errors
    /// Rejects invalid video dimensions, control data, or an out-of-picture area.
    pub fn render_area(
        &self,
        pts: u64,
        size: (u16, u16),
        enabled: bool,
    ) -> io::Result<Option<dvd_p4_dvd_menu::nav::Rect>> {
        let key = self.render_key(pts, size, &[0; 16], false, enabled)?;
        let Some(state) = key.1.filter(|s| s.visible && (enabled || s.forced)) else {
            return Ok(None);
        };
        if state.area.right >= size.0 || state.area.bottom >= size.1 {
            return Err(invalid("SPU exceeds video dimensions"));
        }
        Ok(Some(state.area))
    }

    /// Writes every RGBA pixel in the authored rectangle. No canvas clear is needed.
    /// The code cache belongs to this pipeline and survives opacity changes.
    /// A hidden overlay accepts an empty buffer and records the cleared state.
    /// # Errors
    /// Rejects wrong buffer lengths or malformed SPU data.
    #[allow(clippy::too_many_arguments)]
    pub fn render_cropped_into<B: AsMut<[u8]>>(
        &mut self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
        rgba: &mut [u8],
        codes: &mut SpuCodeCache<B>,
    ) -> io::Result<()> {
        let key = self.render_key(pts, size, palette, action, enabled)?;
        let Some(area) = self.render_area(pts, size, enabled)? else {
            if !rgba.is_empty() {
                return Err(invalid("hidden SPU buffer length"));
            }
            self.last_key = Some(key);
            return Ok(());
        };
        let width = usize::from(area.right - area.left) + 1;
        let height = usize::from(area.bottom - area.top) + 1;
        if rgba.len() != width * height * 4 {
            return Err(invalid("cropped overlay buffer length"));
        }
        self.draw(pts, key, (area.left, area.top), width, rgba, codes)?;
        self.last_key = Some(key);
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn draw<B: AsMut<[u8]>>(
        &self,
        pts: u64,
        key: RenderKey,
        origin: (u16, u16),
        stride: usize,
        rgba: &mut [u8],
        cache: &mut SpuCodeCache<B>,
    ) -> io::Result<()> {
        let Some((_, bytes)) = &self.current else {
            return Ok(());
        };
        let Some(state) = key.1.filter(|s| s.visible && (key.5 || s.forced)) else {
            return Ok(());
        };
        if state.area.right >= key.6.0 || state.area.bottom >= key.6.1 {
            return Err(invalid("SPU exceeds video dimensions"));
        }
        let width = usize::from(state.area.right - state.area.left) + 1;
        let count = width * (usize::from(state.area.bottom - state.area.top) + 1);
        let codes = cache.storage.as_mut();
        if codes.len() < count {
            return Err(invalid("SPU code buffer length"));
        }
        let code_key = (self.revision, state.area, state.fields);
        if cache.key != Some(code_key) {
            // Invalidate before decoding: a failed decode can partially write codes.
            cache.key = None;
            Unit::parse(bytes)
                .and_then(|unit| unit.pixels(state, codes))
                .map_err(invalid)?;
            cache.key = Some(code_key);
        }
        let rgb: [[u8; 3]; 16] = core::array::from_fn(|index| {
            let p = key.7[index];
            let luma = f64::from((p >> 16) & 255) - 16.0;
            let cr = f64::from((p >> 8) & 255) - 128.0;
            let cb = f64::from(p & 255) - 128.0;
            [
                1.164_383 * luma + 1.596_027 * cr,
                1.164_383 * luma - 0.391_762 * cb - 0.812_968 * cr,
                1.164_383 * luma + 2.017_232 * cb,
            ]
            .map(|v| v.clamp(0.0, 255.0) as u8)
        });
        let highlight = self
            .highlights
            .as_ref()
            .filter(|h| h.active(pts))
            .and_then(|h| {
                h.button(self.selected)
                    .filter(|b| b.colour != 0)
                    .map(|b| (b, h.colours[usize::from(b.colour - 1)][usize::from(key.3)]))
            });
        for (row, codes) in codes[..count].chunks_exact(width).enumerate() {
            let y = usize::from(state.area.top) + row;
            let start = ((y - usize::from(origin.1)) * stride
                + usize::from(state.area.left - origin.0))
                * 4;
            for (column, (&code, pixel)) in codes
                .iter()
                .zip(
                    rgba[start..start + width * 4]
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut(),
                )
                .enumerate()
            {
                let x = usize::from(state.area.left) + column;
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
                pixel[3] = ((alpha >> (code * 4)) & 15) as u8 * 17;
                // Transparent pixels have one representation in the RGBA canvas.
                let colour = if pixel[3] == 0 { [0; 3] } else { rgb[index] };
                pixel[..3].copy_from_slice(&colour);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn clock_reset_preserves_new_segment_packets_and_clears_future_old_cues() {
        let mut overlays = super::Overlays::default();
        overlays.spu.push_back((10, vec![1]));
        overlays.spu.push_back((150, vec![2])); // Old segment's future cue.
        overlays.reset_at(100);
        overlays.spu.push_back((90, vec![3])); // New cue overlaps boundary.
        overlays.update(95, 1);
        assert_eq!(overlays.current, Some((10, vec![1])));
        overlays.update(100, 1);
        assert_eq!(overlays.current, Some((90, vec![3])));
        assert!(overlays.spu.is_empty());
        overlays.reset_at(200);
        overlays.update(200, 1);
        assert!(overlays.current.is_none());
    }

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
        let visible = |overlays: &mut Overlays, pts, enabled| {
            overlays
                .render(pts, (2, 2), &[0; 16], false, enabled)
                .unwrap()
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] != 0)
        };
        for (update, pts, enabled, expected) in [
            (true, 89_999, true, false),
            (true, 90_000, true, true),
            (false, 90_000, false, false),
            (false, 90_000, true, true),
            (false, 91_024, true, false),
        ] {
            if update {
                overlays.update(pts, 1);
            }
            assert_eq!(visible(&mut overlays, pts, enabled), expected);
        }
        bytes[10] = 0; // Forced start, not normal start.
        overlays.spu.push_back((92_000, bytes));
        overlays.update(92_000, 1);
        for (pts, expected) in [(92_000, true), (93_024, false)] {
            assert_eq!(visible(&mut overlays, pts, false), expected);
        }
        let mut cleared = Overlays::default();
        assert!(!visible(&mut cleared, 92_000, true));
    }
    #[test]
    fn hidden_subtitle_and_menu_changes_do_not_rebuild_a_transparent_canvas() {
        // Normal 2x2 subtitle. A changed unit and palette are invisible with subtitles off.
        let mut unit = vec![
            0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 1, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0,
            0, 1, 6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
        ];
        let mut o = Overlays::default();
        assert_eq!(
            o.render(0, (2, 2), &[0; 16], false, false)
                .unwrap()
                .unwrap(),
            [0; 16]
        );
        o.spu.push_back((10, unit.clone()));
        o.update(10, 1);
        o.selected = 2;
        assert!(
            o.render(10, (2, 2), &[123; 16], true, false)
                .unwrap()
                .is_none()
        );
        unit[10] = 0; // Forced start is visible even with subtitles off.
        o.spu.push_back((20, unit));
        o.update(20, 1);
        assert!(
            o.render(20, (2, 2), &[0; 16], false, false)
                .unwrap()
                .unwrap()[3]
                > 0
        );
        assert_eq!(
            o.render(1044, (2, 2), &[0; 16], false, false)
                .unwrap()
                .unwrap(),
            [0; 16]
        );
        assert!(
            o.render(1045, (2, 2), &[123; 16], true, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn repeated_spu_and_control_only_nav_keep_the_cached_canvas() {
        let bytes = vec![
            0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 1, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0,
            0, 1, 6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
        ];
        let palette = [0; 16];
        let mut overlays = Overlays::default();
        overlays.spu.push_back((90_000, bytes.clone()));
        overlays.update(90_000, 1);
        assert!(
            overlays
                .render(90_000, (2, 2), &palette, false, true)
                .unwrap()
                .is_some()
        );

        overlays.spu.push_back((90_100, bytes));
        overlays.update(90_100, 1);
        assert!(
            overlays
                .render(90_100, (2, 2), &palette, false, true)
                .unwrap()
                .is_none()
        );

        let mut pci = [0; 979];
        pci[0x61] = 1;
        pci[0x6e] = 0x10;
        pci[0x71] = 1;
        pci[0x62..0x66].copy_from_slice(&90_000_u32.to_be_bytes());
        pci[0x66..0x6e].fill(255);
        let mut highlight = Highlights::parse(&pci).unwrap();
        highlight.buttons[0].colour = 1;
        highlight.colours[0] = [1, 2];
        let nav = Nav {
            single_reference_end: None,
            interleave: None,
            sector: 0,
            end_sector: 1,
            vob: 1,
            cell: 1,
            start: 90_100,
            end: 180_000,
            highlights: highlight,
        };
        overlays.nav.push_back(nav.clone());
        overlays.update(90_100, 1);
        assert!(
            overlays
                .render(90_100, (2, 2), &palette, false, true)
                .unwrap()
                .is_some()
        );

        let mut control_only = nav;
        control_only.start = 90_200;
        control_only.highlights.status = 2;
        control_only.highlights.prohibited = 1;
        overlays.nav.push_back(control_only);
        overlays.update(90_200, 1);
        assert!(
            overlays
                .render(90_200, (2, 2), &palette, false, true)
                .unwrap()
                .is_none()
        );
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
    fn forced_actions_wait_for_selection_end_and_fire_once() {
        let mut bytes = [0; 979];
        bytes[0x61] = 1;
        bytes[0x6e] = 0x10;
        bytes[0x71] = 2;
        bytes[0x75] = 1;
        bytes[0x62..0x66].copy_from_slice(&90_000_u32.to_be_bytes());
        bytes[0x66..0x6a].copy_from_slice(&120_000_u32.to_be_bytes());
        bytes[0x6a..0x6e].copy_from_slice(&120_000_u32.to_be_bytes());
        bytes[0x98..0xa0].copy_from_slice(&[0x30, 1, 0, 0, 0, 0, 0, 0]);
        bytes[0xaa..0xb2].copy_from_slice(&[0x30, 2, 0, 0, 0, 0, 0, 0]);
        let mut nav = Nav {
            single_reference_end: None,
            interleave: None,
            sector: 0,
            end_sector: 1,
            vob: 1,
            cell: 1,
            start: 45_000,
            end: 180_000,
            highlights: Highlights::parse(&bytes).unwrap(),
        };
        for (action, command) in [(1, 1), (63, 2)] {
            let mut overlays = Overlays::default();
            nav.highlights.forced_action = action;
            overlays.nav.push_back(nav.clone());
            assert_eq!(overlays.update(45_000, 1), None);
            assert_eq!(overlays.update(90_000, 1), None);
            let selected = overlays
                .input(
                    MenuInputContext {
                        pts_90khz: 100_000,
                        pgc_prohibited: 0,
                        paused: false,
                        action_pending: false,
                    },
                    MenuInput::Select {
                        button: 2,
                        activate: false,
                    },
                )
                .unwrap();
            assert_eq!(selected.button, 2);
            assert_eq!(overlays.update(119_999, 2), None);
            assert_eq!(
                overlays.update(120_000, 2),
                Some([0x30, command, 0, 0, 0, 0, 0, 0])
            );
            assert_eq!(overlays.update(120_001, 2), None);
        }
        let mut overlays = Overlays::default();
        nav.highlights.end = u32::MAX;
        nav.highlights.selection_end = u32::MAX;
        overlays.nav.push_back(nav);
        assert_eq!(overlays.update(u64::from(u32::MAX), 2), None);
        assert_eq!(overlays.selected, 2);
    }
}

#[cfg(test)]
mod buffer_tests {
    use super::*;

    #[test]
    fn cropped_fades_preserve_codes_and_new_units_replace_them() {
        // Independent 2x2 bitmap at (3,4), then alpha 7/15, then stop.
        let mut unit = vec![
            0, 44, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 0, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0x30, 4,
            0, 0x40, 5, 6, 0, 4, 0, 5, 0xff, 0, 1, 0, 38, 4, 0x77, 0x77, 0xff, 0, 2, 0, 38, 2,
            0xff,
        ];
        let mut overlay = Overlays::default();
        let mut codes = SpuCodeCache::new([0; 4]);
        let mut pixels = [0xa5; 16];
        let mut palette = [0x0010_8080; 16];
        palette[1] = 0x00eb_8080;
        overlay.spu.push_back((0, unit.clone()));
        overlay.update(0, 1);
        let area = overlay.render_area(0, (16, 16), false).unwrap().unwrap();
        assert_eq!((area.left, area.top, area.right, area.bottom), (3, 4, 4, 5));
        for (pts, alpha) in [(0, 255), (1024, 119)] {
            overlay
                .render_cropped_into(
                    pts,
                    (16, 16),
                    &palette,
                    false,
                    false,
                    &mut pixels,
                    &mut codes,
                )
                .unwrap();
            assert_eq!(&pixels[..8], &[254, 254, 254, alpha, 254, 254, 254, alpha]);
            assert_eq!(&pixels[8..], &[0, 0, 0, alpha, 0, 0, 0, alpha]);
        }
        assert!(
            overlay
                .render_area(2048, (16, 16), false)
                .unwrap()
                .is_none()
        );
        assert!(overlay.render_area(0, (4, 5), false).is_err());
        assert!(
            overlay
                .render_cropped_into(
                    0,
                    (16, 16),
                    &palette,
                    false,
                    false,
                    &mut pixels[..15],
                    &mut codes
                )
                .is_err()
        );
        // Same area and field offsets, different RLE: stale codes must not survive.
        unit[4] = 0xa0;
        unit[5] = 0x90;
        overlay.spu.push_back((3000, unit));
        overlay.update(3000, 1);
        overlay
            .render_cropped_into(
                3000,
                (16, 16),
                &palette,
                false,
                false,
                &mut pixels,
                &mut codes,
            )
            .unwrap();
        assert_eq!(&pixels[..4], &[0, 0, 0, 255]);
        assert_eq!(&pixels[8..12], &[254, 254, 254, 255]);
        // A highlight uses native coordinates, not cropped-buffer coordinates.
        let mut highlight = Highlights {
            status: 1,
            count: 1,
            end: u32::MAX,
            ..Highlights::parse(&[0; 979]).unwrap()
        };
        highlight.buttons[0].colour = 1;
        highlight.buttons[0].bounds = dvd_p4_dvd_menu::nav::Rect {
            left: 3,
            right: 3,
            top: 4,
            bottom: 4,
        };
        highlight.colours[0][0] = 0x0100_ffff; // Code2 maps to white only inside the button.
        overlay.highlights = Some(highlight);
        overlay.selected = 1;
        overlay
            .render_cropped_into(
                3000,
                (16, 16),
                &palette,
                false,
                false,
                &mut pixels,
                &mut codes,
            )
            .unwrap();
        assert_eq!(&pixels[..8], &[254, 254, 254, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn caller_buffers_match_owned_render_and_palette_changes_redraw() {
        // Independent two-field, 2x2 SPU with opaque palette entries.
        let unit = vec![
            0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 1, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0,
            0, 1, 6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
        ];
        let mut owned = Overlays::default();
        let mut borrowed = Overlays::default();
        for overlay in [&mut owned, &mut borrowed] {
            overlay.spu.push_back((0, unit.clone()));
            overlay.update(0, 1);
        }
        let black = [0x0010_8080; 16];
        let white = [0x00eb_8080; 16];
        let mut pixels = [0xa5; 16];
        let mut codes = vec![0; 720 * 576];
        assert!(
            borrowed
                .render_into(0, (2, 2), &black, false, true, &mut pixels, &mut codes)
                .unwrap()
        );
        assert_eq!(
            pixels.as_slice(),
            owned
                .render(0, (2, 2), &black, false, true)
                .unwrap()
                .unwrap()
        );
        let before = pixels;
        assert!(
            !borrowed
                .render_into(0, (2, 2), &black, false, true, &mut pixels, &mut codes)
                .unwrap()
        );
        assert_eq!(pixels, before);
        assert!(
            borrowed
                .render_into(0, (2, 2), &white, false, true, &mut pixels, &mut codes)
                .unwrap()
        );
        assert_ne!(pixels, before);
        assert_eq!(
            pixels.as_slice(),
            owned
                .render(0, (2, 2), &white, false, true)
                .unwrap()
                .unwrap()
        );
        assert!(
            borrowed
                .render_into(
                    0,
                    (2, 2),
                    &white,
                    false,
                    true,
                    &mut pixels[..15],
                    &mut codes
                )
                .is_err()
        );
        assert!(
            borrowed
                .render_into(0, (2, 2), &white, false, true, &mut pixels, &mut codes[..3])
                .is_err()
        );
        assert!(borrowed.render(0, (721, 576), &white, false, true).is_err());
    }
}

fn align_subtitle_pts(time: u64, reference: u64) -> u64 {
    const WRAP: u64 = 1 << 33;
    let value = (reference & !(WRAP - 1)) | (time & (WRAP - 1));
    if value > reference && value - reference > WRAP / 2 {
        value.checked_sub(WRAP).unwrap_or(value)
    } else if reference > value && reference - value > WRAP / 2 {
        value.saturating_add(WRAP)
    } else {
        value
    }
}

/// Bounded selected-substream assembly and presentation state. Platforms own
/// the output canvas.
pub struct SubtitlePipeline {
    assembly: Assembly,
    overlays: Overlays,
    selected: Option<u8>,
    max_queued_bytes: usize,
    max_queued_nav: usize,
}
impl SubtitlePipeline {
    /// Creates a pipeline for a physical DVD subpicture stream (0 through 31).
    /// # Errors
    /// Rejects invalid streams or a queue budget smaller than one maximum SPU.
    pub fn new(selected: Option<u8>, max_queued_bytes: usize) -> io::Result<Self> {
        Self::with_nav_limit(selected, max_queued_bytes, 64)
    }
    /// Creates a pipeline with a platform-specific NAV queue bound.
    /// # Errors
    /// Rejects invalid streams, SPU budgets, or NAV limits outside 1 through 64.
    pub fn with_nav_limit(
        selected: Option<u8>,
        max_queued_bytes: usize,
        max_queued_nav: usize,
    ) -> io::Result<Self> {
        if selected.is_some_and(|stream| stream > 31)
            || max_queued_bytes < MAX_BYTES
            || !(1..=64).contains(&max_queued_nav)
        {
            return Err(invalid("subtitle pipeline limits"));
        }
        Ok(Self {
            assembly: Assembly::default(),
            overlays: Overlays::default(),
            selected,
            max_queued_bytes,
            max_queued_nav,
        })
    }
    /// Adds a private-stream PES payload, including its substream identifier.
    /// Timestamps must use the same unwrapped timeline as `update`.
    /// Unselected substreams do not affect partial selected-stream assembly.
    /// # Errors
    /// Rejects malformed selected packets or a queue over its byte/unit bound.
    pub fn push(&mut self, pts: Option<u64>, payload: &[u8]) -> io::Result<()> {
        let Some(selected) = self.selected else {
            return Ok(());
        };
        if payload.first() != Some(&(0x20 + selected)) {
            return Ok(());
        }
        let mut queued_bytes: usize = self.overlays.spu.iter().map(|(_, bytes)| bytes.len()).sum();
        let current_pts = self.overlays.current.as_ref().map(|(pts, _)| *pts);
        let queue = &mut self.overlays.spu;
        let limit = self.max_queued_bytes;
        self.assembly.push(pts, &payload[1..], |pts, bytes| {
            let pts = queue
                .back()
                .map(|(pts, _)| *pts)
                .or(current_pts)
                .map_or(pts, |reference| align_subtitle_pts(pts, reference));
            if queue.len() >= 64 || bytes.len() > limit.saturating_sub(queued_bytes) {
                return Err(invalid("subtitle queue budget"));
            }
            if queue.back().is_some_and(|(previous, _)| *previous > pts) {
                return Err(invalid("subtitle timestamp order"));
            }
            queued_bytes += bytes.len();
            queue.push_back((pts, bytes));
            Ok(())
        })
    }
    /// Checks that the selected substream ends at a complete SPU boundary.
    /// # Errors
    /// Rejects a truncated selected unit.
    pub fn finish(&self) -> io::Result<()> {
        self.assembly.finish()
    }
    /// Advances subtitle and navigation state to a decoded picture time.
    /// Returns a forced navigation action, if one becomes active.
    pub fn update(&mut self, pts: u64, preferred: u8) -> Option<[u8; 8]> {
        self.overlays.update(pts, preferred)
    }
    /// Applies an input to the active DVD button group.
    pub fn menu_input(
        &mut self,
        context: MenuInputContext,
        input: MenuInput,
    ) -> Option<MenuSelection> {
        self.overlays.input(context, input)
    }
    /// Returns the selected NAV button, or zero before selection.
    #[must_use]
    pub fn selected_button(&self) -> u8 {
        self.overlays.selected
    }
    /// Returns active NAV user-operation limits for menu commands.
    #[must_use]
    pub fn menu_prohibited(&self, pts: u64) -> u32 {
        self.overlays
            .active(pts)
            .map_or(0, |highlights| highlights.prohibited)
    }
    /// Aligns raw 33-bit PES times to the current unwrapped video clock.
    /// A subtitle must be within half a PTS wrap of the picture reference.
    pub fn align_pts(&mut self, reference: u64) {
        for (time, _) in &mut self.overlays.spu {
            *time = align_subtitle_pts(*time, reference);
        }
        if let Some((time, _)) = &mut self.overlays.current {
            *time = align_subtitle_pts(*time, reference);
        }
    }
    /// Returns whether the current SPU is visible at the picture time.
    /// # Errors
    /// Rejects malformed control sequences.
    pub fn visible(&self, pts: u64) -> io::Result<bool> {
        self.overlays
            .current
            .as_ref()
            .map_or(Ok(false), |(start, bytes)| {
                Unit::parse(bytes)
                    .and_then(|unit| unit.state(pts.saturating_sub(*start)))
                    .map(|state| state.visible)
                    .map_err(invalid)
            })
    }
    /// Reports whether composition changed without allocating an output canvas.
    /// # Errors
    /// Rejects invalid dimensions or malformed control sequences.
    pub fn needs_render(
        &self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
    ) -> io::Result<bool> {
        self.overlays
            .needs_render(pts, size, palette, action, enabled)
    }

    /// Reports the selected unit's forced-display state at this picture time.
    /// # Errors
    /// Rejects malformed SPU control sequences.
    pub fn forced(&self, pts: u64) -> io::Result<bool> {
        self.overlays
            .current
            .as_ref()
            .map_or(Ok(false), |(start, bytes)| {
                let state = Unit::parse(bytes)
                    .and_then(|unit| unit.state(pts.saturating_sub(*start)))
                    .map_err(invalid)?;
                Ok(state.visible && state.forced)
            })
    }
    /// Active menu buttons must remain visible when ordinary subtitles are off.
    #[must_use]
    pub fn highlight_active(&self, pts: u64) -> bool {
        self.overlays
            .highlights
            .as_ref()
            .is_some_and(|h| h.active(pts) && h.count != 0)
    }

    /// Adds navigation state without exceeding the bounded presentation queue.
    /// # Errors
    /// Rejects a full queue or navigation packets in decreasing time order.
    pub fn push_nav(&mut self, nav: Nav) -> io::Result<()> {
        if self.overlays.nav.len() >= self.max_queued_nav {
            return Err(invalid(("navigation queue full", self.max_queued_nav)));
        }
        if let Some(previous) = self.overlays.nav.back()
            && previous.start > nav.start
        {
            return Err(invalid((
                "navigation time order",
                previous.start,
                nav.start,
            )));
        }
        self.overlays.nav.push_back(nav);
        Ok(())
    }
    /// Renders changed selected subtitles into an owned canvas.
    /// # Errors
    /// Rejects invalid dimensions, malformed units, or allocation failure.
    pub fn render(
        &mut self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
    ) -> io::Result<Option<Vec<u8>>> {
        self.overlays.render(pts, size, palette, action, enabled)
    }
    /// Returns the authored rectangle for a visible overlay.
    /// # Errors
    /// Rejects invalid dimensions or malformed control sequences.
    pub fn render_area(
        &self,
        pts: u64,
        size: (u16, u16),
        enabled: bool,
    ) -> io::Result<Option<dvd_p4_dvd_menu::nav::Rect>> {
        self.overlays.render_area(pts, size, enabled)
    }
    /// Writes a packed authored rectangle with cached SPU pixel codes.
    /// # Errors
    /// Rejects hidden overlays, wrong buffer lengths, or malformed SPU data.
    #[allow(clippy::too_many_arguments)]
    pub fn render_cropped_into<B: AsMut<[u8]>>(
        &mut self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
        pixels: &mut [u8],
        codes: &mut SpuCodeCache<B>,
    ) -> io::Result<()> {
        self.overlays
            .render_cropped_into(pts, size, palette, action, enabled, pixels, codes)
    }
    /// Renders into platform-owned storage without allocation.
    /// # Errors
    /// Rejects invalid dimensions, buffer lengths, or malformed units.
    #[allow(clippy::too_many_arguments)]
    pub fn render_into(
        &mut self,
        pts: u64,
        size: (u16, u16),
        palette: &[u32; 16],
        action: bool,
        enabled: bool,
        pixels: &mut [u8],
        codes: &mut [u8],
    ) -> io::Result<bool> {
        self.overlays
            .render_into(pts, size, palette, action, enabled, pixels, codes)
    }
}

#[cfg(test)]
mod subtitle_pipeline_tests {
    use super::*;
    #[test]
    fn platform_nav_budget_releases_slots_after_presentation() {
        assert!(SubtitlePipeline::with_nav_limit(None, MAX_BYTES, 0).is_err());
        assert!(SubtitlePipeline::with_nav_limit(None, MAX_BYTES, 65).is_err());
        let mut pipeline = SubtitlePipeline::with_nav_limit(None, MAX_BYTES, 2).unwrap();
        let nav = |start| Nav {
            single_reference_end: None,
            interleave: None,
            sector: start,
            end_sector: start,
            vob: 1,
            cell: 1,
            start,
            end: start + 1,
            highlights: Highlights::parse(&[0; 979]).unwrap(),
        };
        pipeline.push_nav(nav(1)).unwrap();
        pipeline.push_nav(nav(2)).unwrap();
        assert!(pipeline.push_nav(nav(3)).is_err());
        assert_eq!(pipeline.update(1, 1), None);
        pipeline.push_nav(nav(3)).unwrap();
        assert!(pipeline.push_nav(nav(2)).is_err());
        assert_eq!(pipeline.update(3, 1), None);
        pipeline.push_nav(nav(4)).unwrap();
        assert!(!pipeline.highlight_active(4));
    }

    fn unit(forced: bool) -> Vec<u8> {
        vec![
            0,
            36,
            0,
            6,
            0x90,
            0xa0,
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
            0,
            1,
            0,
            0,
            1,
            6,
            0,
            4,
            0,
            5,
            0xff,
            0,
            1,
            0,
            30,
            2,
            0xff,
        ]
    }
    #[test]
    fn selected_stream_survives_every_split_and_unselected_interleaving() {
        let bytes = unit(true);
        for split in 0..=bytes.len() {
            let mut pipeline = SubtitlePipeline::new(Some(2), MAX_BYTES).unwrap();
            let mut first = vec![0x22];
            first.extend_from_slice(&bytes[..split]);
            pipeline.push(Some(90_000), &first).unwrap();
            pipeline.push(None, &[0x21, 0xff, 0xff]).unwrap();
            let mut last = vec![0x22];
            last.extend_from_slice(&bytes[split..]);
            pipeline.push(Some(90_000), &last).unwrap();
            pipeline.finish().unwrap();
            pipeline.update(89_999, 1);
            assert!(!pipeline.forced(89_999).unwrap());
            pipeline.update(90_000, 1);
            assert!(pipeline.forced(90_000).unwrap());
            let pixels = pipeline
                .render(90_000, (2, 2), &[0; 16], false, false)
                .unwrap()
                .unwrap();
            assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0));
            assert!(!pipeline.forced(91_024).unwrap());
        }
    }
    #[test]
    fn queued_subtitles_cross_the_pes_timestamp_wrap() {
        let wrap = 1_u64 << 33;
        let mut packet = vec![0x20];
        packet.extend(unit(true));
        let mut pipeline = SubtitlePipeline::new(Some(0), MAX_BYTES).unwrap();
        pipeline.push(Some(wrap - 512), &packet).unwrap();
        pipeline.push(Some(512), &packet).unwrap();
        pipeline.align_pts(wrap + 512);
        pipeline.update(wrap + 512, 1);
        assert!(pipeline.visible(wrap + 512).unwrap());
        assert!(pipeline.forced(wrap + 512).unwrap());
        assert!(!pipeline.visible(wrap + 1536).unwrap());
    }

    #[test]
    fn queue_limits_and_truncated_selected_units_fail_explicitly() {
        assert!(SubtitlePipeline::new(Some(32), MAX_BYTES).is_err());
        assert!(SubtitlePipeline::new(None, MAX_BYTES - 1).is_err());
        let mut pipeline = SubtitlePipeline::new(Some(0), MAX_BYTES).unwrap();
        let mut packet = vec![0x20];
        packet.extend(unit(false));
        for time in 0..64 {
            pipeline.push(Some(time), &packet).unwrap();
        }
        assert!(pipeline.push(Some(64), &packet).is_err());
        let mut large = unit(false);
        large.resize(MAX_BYTES, 0);
        large[..2].copy_from_slice(&u16::try_from(MAX_BYTES).unwrap().to_be_bytes());
        let mut large_packet = vec![0x20];
        large_packet.extend(large);
        let mut byte_limited = SubtitlePipeline::new(Some(0), MAX_BYTES).unwrap();
        byte_limited.push(Some(0), &large_packet).unwrap();
        assert!(byte_limited.push(Some(1), &packet).is_err());
        pipeline.update(64, 1);
        pipeline.push(Some(65), &packet).unwrap();
        pipeline.push(Some(66), &[0x20, 0, 36]).unwrap();
        assert!(pipeline.finish().is_err());
    }
}

#[cfg(test)]
mod menu_input_tests {
    use super::*;
    use dvd_p4_dvd_menu::nav::{Button, Rect};
    #[test]
    fn numeric_pages_share_local_arrow_pointer_and_vm_selection() {
        let data = include_bytes!("../../../testdata/generated/nav/buttons.bin");
        let mut menu = Overlays::default();
        menu.nav
            .push_back(Nav::sector(&data[..2048]).unwrap().unwrap());
        menu.update(0, 1);
        let context = MenuInputContext {
            pts_90khz: 0,
            ..context()
        };
        assert_eq!(menu.selected, 2); // Forced local ID; the offset does not apply.
        let chosen = menu
            .input(
                context,
                MenuInput::Numeric {
                    number: 6,
                    activate: true,
                },
            )
            .unwrap();
        assert_eq!(chosen.button, 1);
        assert_eq!(
            dvd_p4_dvd_menu::vm::Machine::default()
                .execute(chosen.action.unwrap())
                .unwrap(),
            dvd_p4_dvd_menu::vm::Action::Title {
                local: true,
                title: 1,
                chapter: 6
            }
        );
        assert_eq!(
            menu.input(context, MenuInput::Move(MenuDirection::Right))
                .unwrap()
                .button,
            2
        );
        assert_eq!(
            menu.input(
                context,
                MenuInput::Point {
                    x: 1.0,
                    y: 51.0,
                    activate: false
                }
            )
            .unwrap()
            .button,
            1
        );
        for number in [0, 1, 5, 12, u16::MAX] {
            assert_eq!(
                menu.input(
                    context,
                    MenuInput::Numeric {
                        number,
                        activate: true
                    }
                ),
                None
            );
            assert_eq!(menu.selected, 1);
        }
        let control = menu
            .input(
                context,
                MenuInput::Numeric {
                    number: 11,
                    activate: true,
                },
            )
            .unwrap();
        assert_eq!(control.button, 6);
        assert_eq!(
            dvd_p4_dvd_menu::vm::Machine::default()
                .execute(control.action.unwrap())
                .unwrap(),
            dvd_p4_dvd_menu::vm::Action::Link {
                kind: 1,
                value: 1,
                button: 6
            }
        );
        menu.nav
            .push_back(Nav::sector(&data[2048..4096]).unwrap().unwrap());
        menu.update(0, 1);
        assert_eq!(
            menu.input(
                context,
                MenuInput::Numeric {
                    number: 11,
                    activate: true
                }
            )
            .unwrap()
            .button,
            1
        );
    }
    #[test]
    fn reused_highlights_keep_numeric_mapping_until_a_new_page() {
        let data = include_bytes!("../../../testdata/generated/nav/buttons.bin");
        let mut menu = Overlays::default();
        let first = Nav::sector(&data[..2048]).unwrap().unwrap();
        let next = Nav::sector(&data[2048..4096]).unwrap().unwrap();
        menu.nav.push_back(first);
        menu.update(0, 1);
        for status in [2, 3] {
            let mut reused = next.clone();
            reused.highlights.status = status;
            menu.nav.push_back(reused);
            menu.update(0, 1);
            assert_eq!(menu.highlights.as_ref().unwrap().numeric_button(6), Some(1));
            assert_eq!(menu.highlights.as_ref().unwrap().numeric_button(12), None);
        }
        menu.nav.push_back(next);
        menu.update(0, 1);
        assert_eq!(menu.highlights.as_ref().unwrap().numeric_button(6), None);
        assert_eq!(
            menu.highlights.as_ref().unwrap().numeric_button(11),
            Some(1)
        );
    }

    fn menu() -> Overlays {
        let mut buttons = [Button::default(); 36];
        buttons[0] = Button {
            bounds: Rect {
                left: 100,
                right: 199,
                top: 100,
                bottom: 149,
            },
            neighbours: [1, 2, 1, 2],
            auto_action: false,
            colour: 1,
            command: [1; 8],
        };
        buttons[1] = Button {
            bounds: Rect {
                left: 300,
                right: 399,
                top: 100,
                bottom: 149,
            },
            neighbours: [1, 2, 1, 2],
            auto_action: true,
            colour: 1,
            command: [2; 8],
        };
        Overlays {
            selected: 1,
            highlights: Some(Highlights {
                status: 1,
                start: 100,
                end: 1000,
                selection_end: 900,
                count: 2,
                number_offset: 0,
                numeric_count: 2,
                forced_select: 0,
                forced_action: 0,
                buttons,
                colours: [[0; 2]; 3],
                prohibited: 0,
            }),
            ..Overlays::default()
        }
    }
    fn context() -> MenuInputContext {
        MenuInputContext {
            pts_90khz: 500,
            pgc_prohibited: 0,
            paused: false,
            action_pending: false,
        }
    }
    #[test]
    fn authored_neighbours_auto_action_and_explicit_activation() {
        let mut menu = menu();
        assert_eq!(
            menu.input(context(), MenuInput::Move(MenuDirection::Right)),
            Some(MenuSelection {
                button: 2,
                action: Some([2; 8])
            })
        );
        assert_eq!(
            menu.input(context(), MenuInput::Move(MenuDirection::Down)),
            Some(MenuSelection {
                button: 2,
                action: None
            })
        );
        assert_eq!(
            menu.input(context(), MenuInput::Move(MenuDirection::Left)),
            Some(MenuSelection {
                button: 1,
                action: None
            })
        );
        assert_eq!(
            menu.input(context(), MenuInput::Activate),
            Some(MenuSelection {
                button: 1,
                action: Some([1; 8])
            })
        );
        assert_eq!(
            menu.input(
                context(),
                MenuInput::Select {
                    button: 3,
                    activate: true
                }
            ),
            None
        );
        assert_eq!(menu.selected, 1);
    }
    #[test]
    fn pointer_input_uses_native_pixel_bounds_and_rejects_nonfinite_points() {
        let mut menu = menu();
        assert_eq!(
            menu.input(
                context(),
                MenuInput::Point {
                    x: 199.9,
                    y: 149.9,
                    activate: true
                }
            ),
            Some(MenuSelection {
                button: 1,
                action: Some([1; 8])
            })
        );
        for x in [200.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                menu.input(
                    context(),
                    MenuInput::Point {
                        x,
                        y: 100.0,
                        activate: true
                    }
                ),
                None
            );
        }
        assert_eq!(menu.selected, 1);
    }
    #[test]
    fn timing_pause_pending_actions_and_prohibitions_leave_selection_unchanged() {
        let mut menu = menu();
        for context in [
            MenuInputContext {
                pts_90khz: 99,
                ..context()
            },
            MenuInputContext {
                pts_90khz: 900,
                ..context()
            },
            MenuInputContext {
                pts_90khz: 1000,
                ..context()
            },
            MenuInputContext {
                paused: true,
                ..context()
            },
            MenuInputContext {
                action_pending: true,
                ..context()
            },
            MenuInputContext {
                pgc_prohibited: 1 << 17,
                ..context()
            },
        ] {
            assert_eq!(
                menu.input(context, MenuInput::Move(MenuDirection::Right)),
                None
            );
            assert_eq!(menu.selected, 1);
        }
        menu.highlights.as_mut().unwrap().prohibited = 1 << 17;
        assert_eq!(menu.input(context(), MenuInput::Activate), None);
        assert_eq!(menu.selected, 1);
    }
}
