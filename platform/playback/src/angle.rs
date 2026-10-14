//! Selected fixed-angle sector traversal. Sources: `docs/DVD_NAVIGATION.md`.
//! The platform supplies reads. This module retains bounded sector spans.
use dvd_p4_dvd_ifo::{Cell, VobSector};
use dvd_p4_dvd_menu::nav::Nav;
use std::io;

const MAX_SPANS: usize = 8192;
const MAX_NAV_READS: usize = 65536;

fn invalid(message: &'static str) -> io::Error {
    io::Error::other(message)
}

fn read_nav(
    cell: Cell,
    sector: u32,
    reads: &mut usize,
    read: &mut impl FnMut(u32, &mut [u8; 2048]) -> io::Result<()>,
) -> io::Result<Nav> {
    *reads += 1;
    if *reads > MAX_NAV_READS {
        return Err(invalid("angle NAV read budget exceeded"));
    }
    let mut bytes = [0; 2048];
    read(sector, &mut bytes)?;
    let nav = Nav::sector(&bytes)
        .map_err(|error| io::Error::other(format!("angle NAV: {error:?}")))?
        .ok_or_else(|| invalid("angle span does not start with NAV"))?;
    if nav.sector != sector
        || nav.end_sector > cell.last_sector.0
        || nav.vob != cell.vob_id
        || nav.cell != cell.cell_id
    {
        return Err(invalid("angle NAV/IFO address mismatch"));
    }
    Ok(nav)
}

#[derive(Clone, Copy)]
struct Unit {
    source: Cell,
    sector: u32,
    span: Cell,
    next: Option<u32>,
    reads: usize,
    total: u64,
}

/// Retains resolved units for one media generation and physical VOB extent map.
#[derive(Default)]
pub struct Cache {
    generation: u64,
    files: Vec<(u64, u64)>,
    units: Vec<Unit>,
}
impl Cache {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            generation: 0,
            files: Vec::new(),
            units: Vec::new(),
        }
    }
    /// Installs the source identity. A disc, reset, or extent change drops units.
    pub fn bind(&mut self, generation: u64, files: impl Iterator<Item = (u64, u64)>) {
        let files: Vec<_> = files.collect();
        if self.generation != generation || self.files != files {
            self.clear();
            self.generation = generation;
            self.files = files;
        }
    }
    pub fn clear(&mut self) {
        self.units.clear();
        self.files.clear();
    }
    fn unit(
        &mut self,
        cell: Cell,
        sector: u32,
        total_sectors: u64,
        mut read: impl FnMut(u32, &mut [u8; 2048]) -> io::Result<()>,
    ) -> io::Result<Unit> {
        let at = self.units.partition_point(|unit| unit.sector < sector);
        if let Some(unit) = self.units[at..]
            .iter()
            .take_while(|unit| unit.sector == sector)
            .find(|unit| unit.source == cell && unit.total == total_sectors)
        {
            return Ok(*unit);
        }
        let mut reads = 0;
        let nav = read_nav(cell, sector, &mut reads, &mut read)?;
        let (end, next, unit_end) = if let Some(unit) = nav.interleave {
            if unit.end_sector < nav.end_sector
                || u64::from(unit.end_sector) >= total_sectors
                || unit
                    .next_sector
                    .is_some_and(|next| u64::from(next) >= total_sectors)
            {
                return Err(invalid("angle unit exceeds VOB extent"));
            }
            (
                unit.end_sector.min(cell.last_sector.0),
                unit.next_sector,
                Some(unit.end_sector),
            )
        } else {
            (nav.end_sector, nav.end_sector.checked_add(1), None)
        };
        // Read only NAV blocks to find the last VOBU in this retained span.
        // The resulting cells let shared seek and pre-roll code exclude
        // every other angle, including during an index scan.
        let mut last = nav;
        while last.end_sector < end {
            let at = last
                .end_sector
                .checked_add(1)
                .ok_or_else(|| invalid("angle sector overflow"))?;
            last = read_nav(cell, at, &mut reads, &mut read)?;
            if last.end_sector > end || last.interleave.map(|unit| unit.end_sector) != unit_end {
                return Err(invalid("angle unit has inconsistent VOBU bounds"));
            }
        }

        let next = if end == cell.last_sector.0 {
            None
        } else {
            Some(
                next.filter(|&next| next > end && next <= cell.last_sector.0)
                    .ok_or_else(|| invalid("angle pointer ends before the cell"))?,
            )
        };
        let mut span = cell;
        span.first_sector = VobSector(sector);
        span.last_sector = VobSector(end);
        span.last_vobu_start = VobSector(last.sector);
        span.category &= !0xf700;
        span.command = 0;
        span.still_seconds = 0;
        let unit = Unit {
            source: cell,
            sector,
            span,
            next,
            reads,
            total: total_sectors,
        };
        if self.units.len() == MAX_SPANS {
            self.units.clear();
        }
        self.units.try_reserve(1).map_err(io::Error::other)?;
        let at = self.units.partition_point(|saved| saved.sector < sector);
        self.units.insert(at, unit);
        Ok(unit)
    }

    /// Resolves a complete scan window. Playback uses [`Cursor`] instead.
    /// # Errors
    /// Rejects invalid pointers, cell bounds, and scan/storage limits.
    pub fn spans(
        &mut self,
        cells: &[Cell],
        total_sectors: u64,
        mut read: impl FnMut(u32, &mut [u8; 2048]) -> io::Result<()>,
    ) -> io::Result<Vec<Cell>> {
        let mut cursor = Cursor::new(cells, total_sectors)?;
        let mut spans: Vec<Cell> = Vec::new();
        let mut previous_source = None;
        loop {
            let source = cursor.cells.get(cursor.cell).copied();
            let Some(span) = cursor.next(self, &mut read)? else {
                break;
            };
            if let Some(previous) = spans.last_mut().filter(|previous| {
                source.is_some_and(|cell| cell.category & 0x0400 != 0)
                    && previous_source == source
                    && previous.vob_id == span.vob_id
                    && previous.cell_id == span.cell_id
                    && previous.last_sector.0.checked_add(1) == Some(span.first_sector.0)
            }) {
                previous.last_sector = span.last_sector;
                previous.last_vobu_start = span.last_vobu_start;
            } else {
                if spans.len() == MAX_SPANS {
                    return Err(invalid("angle span capacity exceeded"));
                }
                spans.try_reserve(1).map_err(io::Error::other)?;
                spans.push(span);
            }
            previous_source = source;
        }
        Ok(spans)
    }
}

/// Resolves one selected interleaved unit at a time. Ordinary cells are unchanged.
/// Construction performs no I/O. The cursor never resolves later units early.
pub struct Cursor<'a> {
    cells: &'a [Cell],
    total: u64,
    cell: usize,
    sector: u32,
    reads: usize,
}
impl<'a> Cursor<'a> {
    /// # Errors
    /// Rejects empty routes and invalid IFO sector bounds before any read.
    pub fn new(cells: &'a [Cell], total: u64) -> io::Result<Self> {
        if cells.is_empty() {
            return Err(invalid("empty angle route"));
        }
        for cell in cells {
            if cell.first_sector > cell.last_vobu_start
                || cell.last_vobu_start > cell.last_sector
                || u64::from(cell.last_sector.0) >= total
            {
                return Err(invalid("angle cell exceeds VOB extent"));
            }
        }
        Ok(Self {
            cells,
            total,
            cell: 0,
            sector: cells[0].first_sector.0,
            reads: 0,
        })
    }
    #[must_use]
    pub const fn cell_index(&self) -> usize {
        self.cell
    }

    /// Starts from an already validated selected-angle NAV anchor.
    /// # Errors
    /// Rejects anchors outside the selected IFO route.
    pub fn start_at(&mut self, sector: u32) -> io::Result<()> {
        self.cell = self
            .cells
            .iter()
            .position(|cell| (cell.first_sector.0..=cell.last_sector.0).contains(&sector))
            .ok_or_else(|| invalid("angle anchor outside route"))?;
        self.sector = sector;
        Ok(())
    }
    /// # Errors
    /// Rejects inconsistent units, non-forward pointers, reads, and scan limits.
    pub fn next(
        &mut self,
        cache: &mut Cache,
        read: impl FnMut(u32, &mut [u8; 2048]) -> io::Result<()>,
    ) -> io::Result<Option<Cell>> {
        let Some(&cell) = self.cells.get(self.cell) else {
            return Ok(None);
        };
        let (span, next) = if cell.category & 0x0400 == 0 {
            let mut span = cell;
            span.first_sector = VobSector(self.sector);
            (span, None)
        } else {
            let unit = cache.unit(cell, self.sector, self.total, read)?;
            self.reads += unit.reads;
            if self.reads > MAX_NAV_READS {
                return Err(invalid("angle NAV read budget exceeded"));
            }
            (unit.span, unit.next)
        };
        if let Some(next) = next {
            self.sector = next;
        } else {
            self.cell += 1;
            if let Some(cell) = self.cells.get(self.cell) {
                self.sector = cell.first_sector.0;
            }
        }
        Ok(Some(span))
    }
}

/// Resolves a complete window with an ephemeral cache. Sources: `docs/DVD_NAVIGATION.md`.
/// # Errors
/// Rejects invalid pointers, cell bounds, reads, and scan/storage limits.
pub fn spans(
    cells: &[Cell],
    total_sectors: u64,
    read: impl FnMut(u32, &mut [u8; 2048]) -> io::Result<()>,
) -> io::Result<Vec<Cell>> {
    Cache::new().spans(cells, total_sectors, read)
}

#[cfg(test)]
mod tests {
    use super::*;
    const FIXTURE: &[u8] = include_bytes!("../../../testdata/generated/nav/angle1.bin");
    fn cell() -> Cell {
        Cell {
            category: 0x5c00,
            still_seconds: 0,
            command: 0,
            first_sector: VobSector(10),
            last_vobu_start: VobSector(24),
            last_sector: VobSector(25),
            vob_id: 2,
            cell_id: 1,
        }
    }
    fn run(bytes: &[u8]) -> io::Result<Vec<Cell>> {
        spans(&[cell()], (bytes.len() / 2048) as u64, |sector, dst| {
            dst.copy_from_slice(&bytes[sector as usize * 2048..(sector as usize + 1) * 2048]);
            Ok(())
        })
    }
    #[test]
    fn incremental_units_start_without_future_reads_and_cache_invalidation_is_scoped() {
        let cells = [cell()];
        let mut cache = Cache::new();
        cache.bind(1, [(100, FIXTURE.len() as u64)].into_iter());
        let mut cursor = Cursor::new(&cells, 28).unwrap();
        let mut reads = Vec::new();
        let mut read = |sector, dst: &mut [u8; 2048]| {
            reads.push(sector);
            dst.copy_from_slice(&FIXTURE[sector as usize * 2048..(sector as usize + 1) * 2048]);
            Ok(())
        };
        let first = cursor.next(&mut cache, &mut read).unwrap().unwrap();
        assert_eq!((first.first_sector.0, first.last_sector.0), (10, 13));
        assert_eq!(reads, [10, 12]);
        cache.bind(1, [(100, FIXTURE.len() as u64)].into_iter());
        let mut warm = Cursor::new(&cells, 28).unwrap();
        assert_eq!(
            warm.next(&mut cache, |_, _| panic!("cached unit read"))
                .unwrap(),
            Some(first)
        );
        for (generation, lba) in [(2, 100), (2, 200)] {
            cache.bind(generation, [(lba, FIXTURE.len() as u64)].into_iter());
            let mut cold = Cursor::new(&cells, 28).unwrap();
            let mut count = 0;
            cold.next(&mut cache, |sector, dst| {
                count += 1;
                dst.copy_from_slice(&FIXTURE[sector as usize * 2048..(sector as usize + 1) * 2048]);
                Ok(())
            })
            .unwrap();
            assert_eq!(count, 2);
        }
        let mut from_anchor = Cursor::new(&cells, 28).unwrap();
        from_anchor.start_at(20).unwrap();
        let span = from_anchor
            .next(&mut cache, |sector, dst| {
                assert_eq!(sector, 20);
                dst.copy_from_slice(&FIXTURE[20 * 2048..21 * 2048]);
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert_eq!((span.first_sector.0, span.last_sector.0), (20, 21));
        // Later damage is detected when needed, after the first unit is usable.
        let mut fresh = Cache::new();
        let mut cursor = Cursor::new(&cells, 28).unwrap();
        assert!(
            cursor
                .next(&mut fresh, |sector, dst| {
                    dst.copy_from_slice(
                        &FIXTURE[sector as usize * 2048..(sector as usize + 1) * 2048],
                    );
                    Ok(())
                })
                .unwrap()
                .is_some()
        );
        assert!(
            cursor
                .next(&mut fresh, |_, _| Err(io::Error::other(
                    "damaged later unit"
                )))
                .is_err()
        );
    }

    #[test]
    fn fixed_angle_skips_other_angles_and_preserves_seek_bounds() {
        let mut reads = Vec::new();
        let result = spans(&[cell()], (FIXTURE.len() / 2048) as u64, |sector, dst| {
            reads.push(sector);
            dst.copy_from_slice(&FIXTURE[sector as usize * 2048..(sector as usize + 1) * 2048]);
            Ok(())
        })
        .unwrap();
        assert_eq!(reads, [10, 12, 20, 24]);
        assert_eq!(
            result
                .iter()
                .map(|cell| (
                    cell.first_sector.0,
                    cell.last_vobu_start.0,
                    cell.last_sector.0
                ))
                .collect::<Vec<_>>(),
            [(10, 12, 13), (20, 20, 21), (24, 24, 25)]
        );
        assert!(
            result
                .iter()
                .all(|cell| cell.vob_id == 2 && cell.category & 0xf400 == 0)
        );
        for (vob, category, first, last_nav, last, expected_reads, expected_spans) in [
            (
                3,
                0x9c00,
                14,
                22,
                23,
                vec![14, 22],
                vec![(14, 15), (22, 23)],
            ),
            (4, 0xdc00, 16, 16, 19, vec![16], vec![(16, 19)]),
        ] {
            let selected = Cell {
                vob_id: vob,
                category,
                first_sector: VobSector(first),
                last_vobu_start: VobSector(last_nav),
                last_sector: VobSector(last),
                ..cell()
            };
            let mut reads = Vec::new();
            let spans = spans(&[selected], 28, |sector, dst| {
                reads.push(sector);
                dst.copy_from_slice(&FIXTURE[sector as usize * 2048..(sector as usize + 1) * 2048]);
                Ok(())
            })
            .unwrap();
            assert_eq!(reads, expected_reads);
            assert_eq!(
                spans
                    .iter()
                    .map(|cell| (cell.first_sector.0, cell.last_sector.0))
                    .collect::<Vec<_>>(),
                expected_spans
            );
            assert!(spans.iter().all(|cell| cell.vob_id == vob));
        }
    }
    #[test]
    fn malformed_units_fail_without_following_an_invalid_pointer() {
        for (offset, value) in [
            (0x42d, 0_u32),
            (0x42d, 3),
            (0x42d, 16),
            (0x42d, u32::MAX),
            (0x429, 16),
            (0x40f, 4),
        ] {
            let mut bytes = FIXTURE.to_vec();
            let at = 10 * 2048 + offset;
            bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
            assert!(run(&bytes).is_err());
        }
        let mut bytes = FIXTURE.to_vec();
        bytes[12 * 2048 + 0x420] = 3;
        assert!(run(&bytes).is_err());
    }

    #[test]
    fn one_unit_can_cross_a_cell_boundary_without_reading_other_angles() {
        let mut second = cell();
        second.cell_id = 2;
        second.first_sector = VobSector(26);
        second.last_vobu_start = VobSector(26);
        second.last_sector = VobSector(27);
        let result = spans(&[cell(), second], 28, |sector, dst| {
            dst.copy_from_slice(&FIXTURE[sector as usize * 2048..(sector as usize + 1) * 2048]);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            result
                .iter()
                .map(|cell| (cell.first_sector.0, cell.last_sector.0, cell.cell_id))
                .collect::<Vec<_>>(),
            [(10, 13, 1), (20, 21, 1), (24, 25, 1), (26, 27, 2)]
        );
    }
}
