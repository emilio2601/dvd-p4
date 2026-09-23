//! Optional VTS time maps. Syntax source: docs/SEEKING.md.
use crate::{ErrorKind, Result, TitleSet, View, VobSector, object, table, validate_offsets};

/// A PGC time map borrowed from `VTS_TMAPTI`.
#[derive(Clone, Copy, Debug)]
pub struct TimeMap<'a> {
    view: View<'a>,
    unit_seconds: u8,
    count: u16,
}

impl<'a> TitleSet<'a> {
    /// Returns one PGC's optional time map. An empty map returns `None`.
    ///
    /// # Errors
    /// Rejects invalid table bounds, offsets, counts, or sector order.
    pub fn time_map(self, pgc: u16) -> Result<Option<TimeMap<'a>>> {
        if pgc == 0 || pgc > self.chains {
            return Err(self.file.error(0xd4, ErrorKind::Reference));
        }
        if self.file.address(0xd4)? == 0 {
            return Ok(None);
        }
        let maps = table(self.file, 0xd4)?;
        let count = maps.word(0)?;
        if count != self.chains {
            return Err(maps.error(0, ErrorKind::Count));
        }
        validate_offsets(maps, count, 4, 0)?;
        let view = object(maps, pgc, count, 4, 0)?;
        let unit_seconds = view.byte(0)?;
        let entries = view.word(2)?;
        if unit_seconds == 0 && entries == 0 {
            return Ok(None);
        }
        if unit_seconds == 0 || entries == 0 {
            return Err(view.error(0, ErrorKind::Count));
        }
        view.slice(4, usize::from(entries) * 4)?;
        let mut previous = None;
        for number in 0..usize::from(entries) {
            let sector = view.dword(4 + number * 4)? & 0x7fff_ffff;
            if previous.is_some_and(|prior| sector <= prior) {
                return Err(view.error(4 + number * 4, ErrorKind::SectorRange));
            }
            previous = Some(sector);
        }
        Ok(Some(TimeMap {
            view,
            unit_seconds,
            count: entries,
        }))
    }
}

impl TimeMap<'_> {
    #[must_use]
    pub const fn unit_seconds(self) -> u8 {
        self.unit_seconds
    }

    #[must_use]
    pub const fn entry_count(self) -> u16 {
        self.count
    }

    /// Returns a VOBU at least one map interval before `target`.
    /// `target` is in 90 kHz ticks from the start of the PGC. The caller must
    /// validate the NAV sector and time before using this address.
    #[must_use]
    pub fn sector_before(self, target: u32) -> Option<(VobSector, u32)> {
        let interval = u64::from(self.unit_seconds) * 90_000;
        let period = u64::from(target) / interval;
        let number = usize::try_from(period.checked_sub(2)?).ok()?;
        if number >= usize::from(self.count) {
            return None;
        }
        let at = 4 + number * 4;
        let bytes = self.view.bytes.get(at..at + 4)?;
        let sector = VobSector(u32::from_be_bytes(bytes.try_into().ok()?) & 0x7fff_ffff);
        let seconds = u32::try_from((number + 1) * usize::from(self.unit_seconds)).ok()?;
        Some((sector, seconds.checked_mul(90_000)?))
    }

    /// Returns two neighboring map sectors near `target` for a local density
    /// estimate. A discontinuity marker makes that estimate unavailable.
    #[must_use]
    pub fn local_sectors_per_second(self, target: u32) -> Option<u32> {
        if self.count < 2 {
            return None;
        }
        let period =
            usize::try_from(u64::from(target) / (u64::from(self.unit_seconds) * 90_000)).ok()?;
        let later = period.clamp(1, usize::from(self.count) - 1);
        let first = 4 + (later - 1) * 4;
        let second = first + 4;
        let a = u32::from_be_bytes(self.view.bytes.get(first..first + 4)?.try_into().ok()?);
        let b = u32::from_be_bytes(self.view.bytes.get(second..second + 4)?.try_into().ok()?);
        if (a | b) & 0x8000_0000 != 0 {
            return None;
        }
        (b - a).checked_div(u32::from(self.unit_seconds))
    }
}
