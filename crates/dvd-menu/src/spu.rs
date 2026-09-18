//! DVD subpicture control and run decoding into caller-owned pixel storage.
use crate::{Error, Result, nav::Rect, word};
pub const MAX_BYTES: usize = 53_220;
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct State {
    pub visible: bool,
    pub forced: bool,
    pub colours: u16,
    pub alpha: u16,
    pub area: Rect,
    pub fields: [u16; 2],
}
#[derive(Clone, Copy, Debug)]
pub struct Unit<'a> {
    bytes: &'a [u8],
    control: usize,
}
impl<'a> Unit<'a> {
    /// # Errors
    /// Rejects inconsistent lengths and pointers.
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() > MAX_BYTES || usize::from(word(bytes, 0)?) != bytes.len() {
            return Err(Error::Bounds);
        }
        let control = usize::from(word(bytes, 2)?);
        if control < 4 || control + 4 > bytes.len() {
            return Err(Error::Bounds);
        }
        Ok(Self { bytes, control })
    }
    /// Computes display state at ticks since the PES timestamp.
    /// # Errors
    /// Rejects cycles, unknown commands, invalid areas, and truncated operands.
    pub fn state(self, ticks: u64) -> Result<State> {
        let mut state = State::default();
        let mut at = self.control;
        let mut previous = 0;
        for _ in 0..256 {
            let time = u64::from(word(self.bytes, at)?) * 1024;
            if time < previous {
                return Err(Error::Value);
            }
            previous = time;
            if time > ticks {
                return Ok(state);
            }
            let next = usize::from(word(self.bytes, at + 2)?);
            let mut c = at + 4;
            loop {
                let command = *self.bytes.get(c).ok_or(Error::Bounds)?;
                c += 1;
                match command {
                    0 => {
                        state.visible = true;
                        state.forced = true;
                    }
                    1 => state.visible = true,
                    2 => state.visible = false,
                    3 => {
                        state.colours = word(self.bytes, c)?;
                        c += 2;
                    }
                    4 => {
                        state.alpha = word(self.bytes, c)?;
                        c += 2;
                    }
                    5 => {
                        let b = self.bytes.get(c..c + 6).ok_or(Error::Bounds)?;
                        state.area = Rect {
                            left: u16::from(b[0]) * 16 + u16::from(b[1] >> 4),
                            right: (u16::from(b[1] & 15) << 8) | u16::from(b[2]),
                            top: u16::from(b[3]) * 16 + u16::from(b[4] >> 4),
                            bottom: (u16::from(b[4] & 15) << 8) | u16::from(b[5]),
                        };
                        c += 6;
                    }
                    6 => {
                        state.fields = [word(self.bytes, c)?, word(self.bytes, c + 2)?];
                        c += 4;
                    }
                    0xff => break,
                    _ => return Err(Error::Unsupported),
                }
            }
            if state.area.left > state.area.right
                || state.area.top > state.area.bottom
                || state.area.right >= 720
                || state.area.bottom >= 576
            {
                return Err(Error::Value);
            }
            if next == at {
                return Ok(state);
            }
            if next < c || next >= self.bytes.len() {
                return Err(Error::Value);
            }
            at = next;
        }
        Err(Error::Budget)
    }
    /// Emits two-bit colour codes for the selected display area, in row order.
    /// # Errors
    /// Rejects short output storage, truncated runs, and line overruns.
    pub fn pixels(self, state: State, output: &mut [u8]) -> Result<usize> {
        if state.area.left > state.area.right
            || state.area.top > state.area.bottom
            || state.area.right >= 720
            || state.area.bottom >= 576
        {
            return Err(Error::Value);
        }
        let w = usize::from(state.area.right - state.area.left) + 1;
        let h = usize::from(state.area.bottom - state.area.top) + 1;
        if output.len() < w * h {
            return Err(Error::Bounds);
        }
        for field in 0..2 {
            let mut n = usize::from(state.fields[field]) * 2;
            if n < 8 || n >= self.control * 2 {
                return Err(Error::Bounds);
            }
            for y in (field..h).step_by(2) {
                let mut x = 0;
                while x < w {
                    let mut code = self.nibble(&mut n)?;
                    if code < 4 {
                        code = (code << 4) | self.nibble(&mut n)?;
                        if code < 16 {
                            code = (code << 4) | self.nibble(&mut n)?;
                            if code < 64 {
                                code = (code << 4) | self.nibble(&mut n)?;
                            }
                        }
                    }
                    let count = if code >> 2 == 0 {
                        w - x
                    } else {
                        usize::from(code >> 2)
                    };
                    if x + count > w {
                        return Err(Error::Value);
                    }
                    output[y * w + x..y * w + x + count].fill((code & 3) as u8);
                    x += count;
                }
                n = n.div_ceil(2) * 2;
            }
        }
        Ok(w * h)
    }
    fn nibble(self, at: &mut usize) -> Result<u16> {
        if *at >= self.control * 2 {
            return Err(Error::Bounds);
        }
        let b = self.bytes[*at / 2];
        let v = if (*at).is_multiple_of(2) {
            b >> 4
        } else {
            b & 15
        };
        *at += 1;
        Ok(u16::from(v))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_two_field_bitmap_and_delayed_stop() {
        let bytes = [
            0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 0, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0,
            0, 1, 6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
        ];
        let unit = Unit::parse(&bytes).unwrap();
        let state = unit.state(0).unwrap();
        assert!(state.visible);
        let mut pixels = [0; 4];
        assert_eq!(unit.pixels(state, &mut pixels), Ok(4));
        assert_eq!(pixels, [1, 1, 2, 2]);
        assert!(!unit.state(1024).unwrap().visible);
        for n in 0..bytes.len() {
            assert!(Unit::parse(&bytes[..n]).is_err());
        }
    }
}
