//! NAV presentation and interleaved-unit addresses. Sources: `docs/DVD_NAVIGATION.md`.
use crate::{Error, Result, dword, word};
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rect {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
}
impl Rect {
    #[must_use]
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= f64::from(self.left)
            && x < f64::from(self.right) + 1.0
            && y >= f64::from(self.top)
            && y < f64::from(self.bottom) + 1.0
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Button {
    pub bounds: Rect,
    pub neighbours: [u8; 4],
    pub auto_action: bool,
    pub colour: u8,
    pub command: [u8; 8],
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Highlights {
    pub status: u8,
    pub start: u32,
    pub end: u32,
    pub selection_end: u32,
    pub count: u8,
    /// Offset applied only to numbers entered by the user.
    pub number_offset: u8,
    /// Number of local buttons available to numeric selection.
    pub numeric_count: u8,
    pub forced_select: u8,
    pub forced_action: u8,
    pub buttons: [Button; 36],
    pub colours: [[u32; 2]; 3],
    pub prohibited: u32,
}
impl Highlights {
    /// `FOAC_BTNN` value that activates the button selected at the deadline.
    pub const CURRENT_BUTTON: u8 = 63;

    /// Reads the PCI payload after its substream byte. Native group only.
    /// # Errors
    /// Rejects truncated PCI data, invalid rectangles, groups, and button references.
    pub fn parse(b: &[u8]) -> Result<Self> {
        if b.len() != 979 {
            return Err(Error::Bounds);
        }
        let status = (word(b, 0x60)? & 3) as u8;
        let mut result = Self {
            status,
            start: dword(b, 0x62)?,
            end: dword(b, 0x66)?,
            selection_end: dword(b, 0x6a)?,
            count: b[0x71] & 63,
            number_offset: b[0x70],
            numeric_count: b[0x72] & 63,
            forced_select: b[0x74] & 63,
            forced_action: b[0x75] & 63,
            buttons: [Button::default(); 36],
            colours: [[0; 2]; 3],
            prohibited: dword(b, 8)?,
        };
        if status == 0 {
            result.count = 0;
            result.numeric_count = 0;
            result.number_offset = 0;
            return Ok(result);
        }
        let mode = word(b, 0x6e)?;
        let groups = usize::from((mode >> 12) & 3);
        if groups == 0 || usize::from(result.count) > 36 / groups {
            return Err(Error::Value);
        }
        let group = (0..groups)
            .find(|&g| {
                let ty = (mode >> (8 - g * 4)) & 7;
                ty == 0 || ty & 1 != 0
            })
            .ok_or(Error::Unsupported)?;
        // Some discs advertise more numeric choices than there are button records.
        result.numeric_count = result.numeric_count.min(result.count);
        if result.forced_select > result.count
            || (result.forced_action > result.count && result.forced_action != Self::CURRENT_BUTTON)
        {
            return Err(Error::Value);
        }
        for (n, colours) in result.colours.iter_mut().enumerate() {
            *colours = [dword(b, 0x76 + n * 8)?, dword(b, 0x7a + n * 8)?];
        }
        for n in 0..usize::from(result.count) {
            let at = 0x8e + (group * (36 / groups) + n) * 18;
            let p = &b[at..at + 18];
            let bounds = Rect {
                left: word(p, 0)? >> 4 & 1023,
                right: word(p, 1)? & 1023,
                top: word(p, 3)? >> 4 & 1023,
                bottom: word(p, 4)? & 1023,
            };
            if p[3] >> 6 > 1 {
                return Err(Error::Value);
            }
            let neighbours = [p[6] & 63, p[7] & 63, p[8] & 63, p[9] & 63];
            if bounds.left > bounds.right
                || bounds.top > bounds.bottom
                || bounds.right >= 720
                || bounds.bottom >= 576
                || neighbours.iter().any(|&v| v > result.count)
            {
                return Err(Error::Value);
            }
            result.buttons[n] = Button {
                bounds,
                neighbours,
                auto_action: p[3] & 0xc0 != 0,
                colour: p[0] >> 6,
                command: p[10..18].try_into().map_err(|_| Error::Bounds)?,
            };
        }
        Ok(result)
    }
    #[must_use]
    pub fn button(&self, n: u8) -> Option<&Button> {
        if n == 0 || n > self.count {
            None
        } else {
            self.buttons.get(usize::from(n - 1))
        }
    }
    /// Converts user numeric input to a checked local button ID.
    #[must_use]
    pub fn numeric_button(&self, number: u16) -> Option<u8> {
        let local = u8::try_from(number.checked_sub(u16::from(self.number_offset))?).ok()?;
        (local <= self.numeric_count && self.button(local).is_some()).then_some(local)
    }
    #[must_use]
    pub fn hit(&self, x: f64, y: f64) -> Option<u8> {
        (1..=self.count).find(|&n| self.button(n).is_some_and(|b| b.bounds.contains(x, y)))
    }
    #[must_use]
    pub fn active(&self, pts: u64) -> bool {
        self.status != 0
            && pts >= u64::from(self.start)
            && (self.end == u32::MAX || pts < u64::from(self.end))
    }
}
#[derive(Clone, Debug)]
pub struct Nav {
    pub sector: u32,
    pub end_sector: u32,
    pub vob: u16,
    pub cell: u8,
    pub start: u32,
    pub end: u32,
    pub highlights: Highlights,
    /// Last sector of a VOBU's sole reference picture, when present.
    pub single_reference_end: Option<u32>,
    /// Same-angle interleaved unit metadata, when the DSI ILVU bit is set.
    pub interleave: Option<Interleave>,
}

/// DSI `SML_PBI` fields. Addresses use the current NAV sector as their origin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Interleave {
    pub start: bool,
    pub end: bool,
    pub end_sector: u32,
    /// None denotes the final interleaved unit.
    pub next_sector: Option<u32>,
}
impl Nav {
    /// Recognizes a DVD NAV sector; other sectors return None.
    /// # Errors
    /// Rejects malformed recognized NAV sectors and invalid ILVU pointers.
    pub fn sector(b: &[u8]) -> Result<Option<Self>> {
        if b.len() != 2048 {
            return Err(Error::Bounds);
        }
        if b[0x26..0x2d] != [0, 0, 1, 0xbf, 3, 0xd4, 0] {
            return Ok(None);
        }
        if b[0x400..0x407] != [0, 0, 1, 0xbf, 3, 0xfa, 1] {
            return Err(Error::Value);
        }
        let pci = &b[0x2d..0x400];
        let dsi = &b[0x407..];
        let sector = dword(pci, 0)?;
        if sector != dword(dsi, 4)? {
            return Err(Error::Value);
        }
        let flags = word(dsi, 0x20)?;
        if flags & 0x0fff != 0 || flags & 0xc000 == 0xc000 {
            return Err(Error::Value);
        }
        let interleave = if flags & 0x4000 != 0 {
            let end_sector = sector.checked_add(dword(dsi, 0x22)?).ok_or(Error::Value)?;
            let next = dword(dsi, 0x26)?;
            let next_sector = if next == u32::MAX {
                None
            } else {
                let next = sector.checked_add(next).ok_or(Error::Value)?;
                if next <= end_sector {
                    return Err(Error::Value);
                }
                Some(next)
            };
            Some(Interleave {
                start: flags & 0x2000 != 0,
                end: flags & 0x1000 != 0,
                end_sector,
                next_sector,
            })
        } else {
            None
        };
        let end_sector = sector.checked_add(dword(dsi, 8)?).ok_or(Error::Value)?;
        let refs = [dword(dsi, 12)?, dword(dsi, 16)?, dword(dsi, 20)?];
        let mut previous = 0;
        for offset in refs {
            if offset != 0 {
                if offset < previous || offset > end_sector - sector {
                    return Err(Error::Value);
                }
                previous = offset;
            }
        }
        let single_reference_end =
            (refs[0] != 0 && refs[1] == 0 && refs[2] == 0).then(|| sector + refs[0]);
        Ok(Some(Self {
            sector,
            end_sector,
            vob: word(dsi, 0x18)?,
            cell: dsi[0x1b],
            start: dword(pci, 0xc)?,
            end: dword(pci, 0x10)?,
            highlights: Highlights::parse(pci)?,
            single_reference_end,
            interleave,
        }))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_reference_boundaries_reject_overflow_and_out_of_vobu_addresses() {
        let data = include_bytes!("../../../testdata/generated/nav/stills.bin");
        for (index, expected) in [Some(104), None, None].into_iter().enumerate() {
            let nav = Nav::sector(&data[index * 2048..(index + 1) * 2048])
                .unwrap()
                .unwrap();
            assert_eq!(nav.single_reference_end, expected);
        }
        for index in 3..6 {
            assert!(Nav::sector(&data[index * 2048..(index + 1) * 2048]).is_err());
        }
    }
    #[test]
    fn independent_numeric_pages_keep_local_references_and_wide_numbers() {
        let data = include_bytes!("../../../testdata/generated/nav/buttons.bin");
        for (index, offset) in [5, 10, 255, 255].into_iter().enumerate() {
            let nav = Nav::sector(&data[index * 2048..(index + 1) * 2048])
                .unwrap()
                .unwrap();
            let h = nav.highlights;
            assert_eq!(h.number_offset, offset);
            assert_eq!(h.forced_select, 2);
            assert_eq!(h.button(1).unwrap().neighbours[1], 2);
            assert_eq!(h.hit(1.0, 51.0), Some(1));
            assert_eq!(h.numeric_button(u16::from(offset) + 1), Some(1));
            assert_eq!(h.numeric_button(u16::from(offset)), None);
            assert_eq!(h.numeric_button(0), None);
            assert_eq!(h.numeric_button(u16::MAX), None);
            assert_eq!(
                h.numeric_button(u16::from(offset) + u16::from(h.numeric_count) + 1),
                None
            );
            if index == 3 {
                assert_eq!(h.numeric_button(291), Some(36));
            }
        }
        let mut pci = data[0x2d..0x400].to_vec();
        pci[0x72] = 7;
        let h = Highlights::parse(&pci).unwrap();
        assert_eq!(h.numeric_count, 6);
        assert_eq!(h.numeric_button(11), Some(6));
        assert_eq!(h.numeric_button(12), None);
        pci[0x75] = 7;
        assert_eq!(Highlights::parse(&pci), Err(Error::Value));
        pci[0x75] = 63;
        assert_eq!(Highlights::parse(&pci).unwrap().forced_action, 63);
        pci[0x72] = 0;
        assert_eq!(Highlights::parse(&pci).unwrap().numeric_button(6), None);
        pci[0x74] = 7;
        assert_eq!(Highlights::parse(&pci), Err(Error::Value));
        pci[0x74] = 2;
        pci[0x8e + 7] = 7;
        assert_eq!(Highlights::parse(&pci), Err(Error::Value));
    }
    #[test]
    fn independent_button_bits_and_references() {
        let mut p = [0; 979];
        p[0x61] = 1;
        p[0x6e] = 0x10;
        p[0x71] = 1;
        p[0x74] = 1;
        p[0x8e..0x8e + 10].copy_from_slice(&[0x46, 0x40, 0xc8, 0x03, 0x20, 0x64, 1, 1, 1, 1]);
        let h = Highlights::parse(&p).unwrap();
        assert_eq!(
            h.buttons[0].bounds,
            Rect {
                left: 100,
                right: 200,
                top: 50,
                bottom: 100
            }
        );
        assert_eq!(h.hit(200.9, 100.9), Some(1));
        assert_eq!(h.hit(201.0, 100.0), None);
        p[0x8e + 6] = 2;
        assert_eq!(Highlights::parse(&p), Err(Error::Value));
        assert_eq!(Highlights::parse(&p[..978]), Err(Error::Bounds));
    }
}
