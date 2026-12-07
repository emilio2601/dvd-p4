//! Translate continuous output time to one native DVD clock segment for seeking.
use super::{ClockSegment, Observer, shift_pts};
use dvd_p4_dvd_ifo::Cell;
use std::io;

pub(super) fn seek_segment(
    cells: &[Cell],
    tick: u64,
    mut nav: impl FnMut(&Cell, u32) -> io::Result<(u32, u32)>,
) -> io::Result<(usize, Option<ClockSegment>)> {
    let mut selected = (0, None);
    let mut offset = 0;
    for (index, cell) in cells.iter().enumerate().skip(1) {
        if cell.category & 0x0200 == 0 {
            continue;
        }
        let previous = &cells[index - 1];
        let (_, end) = nav(previous, previous.last_vobu_start.0)?;
        let output_start = shift_pts(u64::from(end), offset);
        if tick / 8 < output_start {
            break;
        }
        let (start, _) = nav(cell, cell.first_sector.0)?;
        offset = output_start.wrapping_sub(u64::from(start)) & super::PTS_MASK;
        selected = (
            index,
            Some(ClockSegment {
                output_start,
                offset,
                sector: cell.first_sector.0,
            }),
        );
    }
    Ok(selected)
}

pub(super) struct NativeSeek<'a> {
    pub output: &'a mut dyn Observer,
    pub offset: u64,
}
impl Observer for NativeSeek<'_> {
    fn seek_target(&self) -> Option<u64> {
        self.output
            .seek_target()
            .map(|tick| tick.wrapping_sub(self.offset * 8) & ((1 << 36) - 1))
    }
    fn seek_ready(&mut self, tick: u64) -> io::Result<()> {
        self.output
            .seek_ready(tick.wrapping_add(self.offset * 8) & ((1 << 36) - 1))
    }
    fn poll(&mut self) -> io::Result<()> {
        self.output.poll()
    }
    fn subpicture(&mut self, pts: Option<u64>, payload: &[u8]) -> io::Result<()> {
        self.output
            .subpicture(pts.map(|pts| shift_pts(pts, self.offset)), payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_dvd_ifo::VobSector;
    #[test]
    fn forward_seek_chooses_native_segment_before_building_an_index() {
        let cells: Vec<_> = (0..3)
            .map(|n| Cell {
                category: if n == 0 { 0 } else { 0x0200 },
                still_seconds: 0,
                command: 0,
                first_sector: VobSector(n * 100),
                last_vobu_start: VobSector(n * 100 + 90),
                last_sector: VobSector(n * 100 + 99),
                vob_id: 1,
                cell_id: u8::try_from(n).unwrap() + 1,
            })
            .collect();
        let read = |cell: &Cell, _: u32| {
            Ok(match cell.cell_id {
                1 => (90_000, 180_000),
                2 => (7_606, 97_606),
                _ => (300, 90_300),
            })
        };
        let (index, segment) = seek_segment(&cells, 200_000 * 8, read).unwrap();
        assert_eq!(index, 1);
        let segment = segment.unwrap();
        assert_eq!(segment.native_tick(200_000 * 8), 27_606 * 8);
        let (index, segment) = seek_segment(&cells, 280_000 * 8, read).unwrap();
        assert_eq!(index, 2);
        assert_eq!(segment.unwrap().native_tick(280_000 * 8), 10_300 * 8);
        assert!(seek_segment(&cells, 179_999 * 8, read).unwrap().1.is_none());
    }
    #[test]
    fn native_seek_translates_ready_time_and_cached_subtitle_pts() {
        struct Capture {
            tick: u64,
            pts: Option<u64>,
        }
        impl Observer for Capture {
            fn seek_target(&self) -> Option<u64> {
                Some(self.tick)
            }
            fn seek_ready(&mut self, tick: u64) -> io::Result<()> {
                self.tick = tick;
                Ok(())
            }
            fn subpicture(&mut self, pts: Option<u64>, _: &[u8]) -> io::Result<()> {
                self.pts = pts;
                Ok(())
            }
        }
        let mut output = Capture {
            tick: 200_000 * 8,
            pts: None,
        };
        let mut native = NativeSeek {
            output: &mut output,
            offset: 172_394,
        };
        assert_eq!(native.seek_target(), Some(27_606 * 8));
        native.seek_ready(27_600 * 8).unwrap();
        native.subpicture(Some(10_000), &[]).unwrap();
        assert_eq!(output.tick, 199_994 * 8);
        assert_eq!(output.pts, Some(182_394));
    }
}
