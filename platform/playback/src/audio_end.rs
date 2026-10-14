//! Selected-audio end lookup. Format sources: `docs/DVD_FORMATS.md` and `docs/SEEKING.md`.
//! Platforms supply bounded input and parser storage and whole-sector reads.
use dvd_p4_dvd_ifo::Cell;
use dvd_p4_dvd_menu::nav::Nav;
use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};
use std::io;

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("audio end lookup: {message}"))
}

/// Selected audio packet identity in a DVD program stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioPacket {
    Private(u8),
    Mpeg(u8),
}

fn read_exact(
    read: &mut impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    mut sector: u32,
    mut bytes: &mut [u8],
) -> io::Result<()> {
    while !bytes.is_empty() {
        let count = read(sector, bytes)?;
        if count == 0 || count > bytes.len() || !count.is_multiple_of(2048) {
            return Err(invalid("invalid sector read length"));
        }
        sector = sector
            .checked_add(u32::try_from(count / 2048).map_err(invalid)?)
            .ok_or_else(|| invalid("sector overflow"))?;
        bytes = &mut bytes[count..];
    }
    Ok(())
}

fn check_nav(bytes: &[u8], sector: u32, cell: Cell, end: u64) -> io::Result<bool> {
    let Some(nav) = Nav::sector(bytes).map_err(|e| invalid(format!("NAV {e:?}")))? else {
        return Ok(false);
    };
    if nav.sector != sector {
        return Err(invalid("NAV address mismatch"));
    }
    if cell.category & 0x0400 != 0 && (nav.vob != cell.vob_id || nav.cell != cell.cell_id) {
        return Ok(false);
    }
    if nav.sector != sector
        || u64::from(nav.end_sector) >= end
        || nav.vob != cell.vob_id
        || nav.cell != cell.cell_id
    {
        return Err(invalid("NAV/IFO address mismatch"));
    }
    Ok(true)
}

/// Finds the byte immediately after the final selected audio PES.
/// The offset counts physical cell ranges in playback order, including repeats
/// and gaps occupied by other angles. Readers use the same physical offsets.
/// Starts at the final IFO VOBU and walks backwards only while audio is absent.
/// Each candidate interval must be a complete program stream fragment beginning
/// at a validated NAV sector. No decoded audio or video is retained.
/// # Errors
/// Rejects invalid storage, IFO/NAV addresses, incomplete PES units, and reads.
#[allow(clippy::too_many_lines)]
pub fn locate(
    cells: &[Cell],
    selected: AudioPacket,
    input: &mut [u8],
    parser_storage: &mut [u8],
    mut read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
) -> io::Result<Option<u64>> {
    if input.is_empty()
        || !input.len().is_multiple_of(2048)
        || parser_storage.len() < MAX_UNIT_BYTES
    {
        return Err(invalid("storage bounds"));
    }
    let mut base = 0_u64;
    for cell in cells {
        if cell.first_sector.0 > cell.last_vobu_start.0
            || cell.last_vobu_start.0 > cell.last_sector.0
        {
            return Err(invalid("IFO VOBU bounds"));
        }
        base = base
            .checked_add(
                (u64::from(cell.last_sector.0) + 1 - u64::from(cell.first_sector.0)) * 2048,
            )
            .ok_or_else(|| invalid("route byte overflow"))?;
    }
    for &cell in cells.iter().rev() {
        base -= (u64::from(cell.last_sector.0) + 1 - u64::from(cell.first_sector.0)) * 2048;
        let mut end = u64::from(cell.last_sector.0) + 1;
        let mut start = cell.last_vobu_start.0;
        loop {
            read_exact(&mut read, start, &mut input[..2048])?;
            if !check_nav(&input[..2048], start, cell, end)? {
                return Err(invalid("missing NAV at VOBU start"));
            }
            let nav = Nav::sector(&input[..2048])
                .map_err(|error| invalid(format!("NAV {error:?}")))?
                .ok_or_else(|| invalid("missing NAV at VOBU start"))?;
            let fragment_end = u64::from(nav.end_sector) + 1;
            let mut parser = ProgramStreamParser::new(parser_storage);
            let mut position = u64::from(start);
            let mut found = None;
            while position < fragment_end {
                let count =
                    usize::try_from((fragment_end - position).min((input.len() / 2048) as u64))
                        .map_err(invalid)?
                        * 2048;
                let block = u32::try_from(position).map_err(invalid)?;
                read_exact(&mut read, block, &mut input[..count])?;
                if position == u64::from(start) && !check_nav(&input[..2048], start, cell, end)? {
                    return Err(invalid("missing NAV at VOBU start"));
                }
                let mut used = 0;
                while used < count {
                    let progress = parser.push(&input[used..count]);
                    used += progress.consumed;
                    match progress.status {
                        Status::Event(Event::PrivateStream1 { payload, .. }) if matches!(selected, AudioPacket::Private(id) if payload.first() == Some(&id)) =>
                        {
                            found = Some(
                                base + (position - u64::from(cell.first_sector.0)) * 2048
                                    + used as u64,
                            );
                        }
                        Status::Event(Event::Audio { stream_id, .. })
                            if selected == AudioPacket::Mpeg(stream_id) =>
                        {
                            found = Some(
                                base + (position - u64::from(cell.first_sector.0)) * 2048
                                    + used as u64,
                            );
                        }
                        Status::Error(e) => return Err(invalid(format!("PS {e:?}"))),
                        Status::NeedInput => break,
                        Status::Event(_) => {}
                    }
                }
                position += (count / 2048) as u64;
            }
            parser
                .finish()
                .map_err(|e| invalid(format!("PES boundary {e:?}")))?;
            if found.is_some() {
                return Ok(found);
            }
            if start == cell.first_sector.0 {
                break;
            }
            end = u64::from(start);
            let mut cursor = start;
            let previous = 'search: loop {
                let first = cursor
                    .saturating_sub(u32::try_from(input.len() / 2048).map_err(invalid)?)
                    .max(cell.first_sector.0);
                let count = (cursor - first) as usize * 2048;
                read_exact(&mut read, first, &mut input[..count])?;
                for (n, bytes) in input[..count]
                    .as_chunks::<2048>()
                    .0
                    .iter()
                    .enumerate()
                    .rev()
                {
                    let sector = first + u32::try_from(n).map_err(invalid)?;
                    if check_nav(bytes, sector, cell, end)? {
                        break 'search sector;
                    }
                }
                if first == cell.first_sector.0 {
                    return Err(invalid("missing preceding NAV"));
                }
                cursor = first;
            };
            start = previous;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_dvd_ifo::VobSector;

    fn cell() -> Cell {
        Cell {
            category: 0,
            still_seconds: 0,
            command: 0,
            first_sector: VobSector(0),
            last_vobu_start: VobSector(2),
            last_sector: VobSector(3),
            vob_id: 1,
            cell_id: 1,
        }
    }
    fn nav(sector: u32) -> [u8; 2048] {
        // Independent length-delimited PS units and PCI/DSI fields.
        // Sources and offsets: docs/DVD_FORMATS.md and docs/SEEKING.md.
        let mut b = [0; 2048];
        b[..6].copy_from_slice(&[0, 0, 1, 0xbe, 0, 32]);
        b[0x26..0x2d].copy_from_slice(&[0, 0, 1, 0xbf, 3, 0xd4, 0]);
        b[0x400..0x407].copy_from_slice(&[0, 0, 1, 0xbf, 3, 0xfa, 1]);
        b[0x2d..0x31].copy_from_slice(&sector.to_be_bytes());
        b[0x40b..0x40f].copy_from_slice(&sector.to_be_bytes());
        b[0x40f..0x413].copy_from_slice(&1_u32.to_be_bytes());
        b[0x41f..0x421].copy_from_slice(&1_u16.to_be_bytes());
        b[0x422] = 1;
        b
    }
    fn packet(stream: u8) -> [u8; 2048] {
        let mut b = [0; 2048];
        b[..16].copy_from_slice(&[
            0, 0, 1, 0xbd, 0, 4, 0x80, 0, 0, stream, 0, 0, 1, 0xbe, 7, 0xf0,
        ]);
        b
    }
    fn mpeg_packet(stream: u8) -> [u8; 2048] {
        let mut b = [0; 2048];
        b[..16].copy_from_slice(&[
            0, 0, 1, stream, 0, 4, 0x80, 0, 0, 0x7f, 0, 0, 1, 0xbe, 7, 0xf0,
        ]);
        b
    }
    fn run(
        sectors: &[[u8; 2048]],
        cells: &[Cell],
        selected: u8,
        blocks: usize,
    ) -> io::Result<(Option<u64>, Vec<u32>)> {
        let mut reads = Vec::new();
        let found = locate(
            cells,
            AudioPacket::Private(selected),
            &mut vec![0; blocks * 2048],
            &mut vec![0; MAX_UNIT_BYTES],
            |sector, dst| {
                reads.push(sector);
                // Deliberately return one sector even when a wider window is requested.
                dst[..2048].copy_from_slice(&sectors[sector as usize]);
                Ok(2048)
            },
        )?;
        Ok((found, reads))
    }
    #[test]
    fn selected_tail_and_repeated_cells_use_playback_offsets() {
        for blocks in [1, 4] {
            let sectors = [nav(0), packet(0x80), nav(2), packet(0x81)];
            assert_eq!(
                run(&sectors, &[cell()], 0x80, blocks).unwrap().0,
                Some(2058)
            );
            assert_eq!(
                run(&sectors, &[cell(), cell()], 0x80, blocks).unwrap().0,
                Some(10250)
            );
            assert_eq!(run(&sectors, &[cell()], 0xa0, blocks).unwrap().0, None);
            let (end, reads) = run(&sectors, &[cell()], 0x81, blocks).unwrap();
            assert_eq!(end, Some(6154));
            assert!(reads.iter().all(|&sector| sector >= 2));
        }
    }
    #[test]
    fn interleaved_tail_skips_foreign_angle_payload_and_keeps_physical_offsets() {
        let mut foreign = nav(2);
        foreign[0x41f..0x421].copy_from_slice(&2_u16.to_be_bytes());
        let sectors = [
            nav(0),
            packet(0x80),
            foreign,
            packet(0x80),
            nav(4),
            packet(0x81),
        ];
        let mut selected = cell();
        selected.category = 0x5c00;
        selected.last_vobu_start = VobSector(4);
        selected.last_sector = VobSector(5);
        assert_eq!(run(&sectors, &[selected], 0x80, 4).unwrap().0, Some(2058));
        assert_eq!(run(&sectors, &[selected], 0x81, 4).unwrap().0, Some(10250));
        assert_eq!(
            run(&sectors, &[selected, selected], 0x80, 4).unwrap().0,
            Some(14346)
        );
    }

    #[test]
    fn mpeg_audio_tail_uses_the_selected_pes_stream() {
        let sectors = [nav(0), mpeg_packet(0xc0), nav(2), mpeg_packet(0xc3)];
        let found = locate(
            &[cell()],
            AudioPacket::Mpeg(0xc3),
            &mut [0; 4 * 2048],
            &mut vec![0; MAX_UNIT_BYTES],
            |sector, output| {
                output[..2048].copy_from_slice(&sectors[sector as usize]);
                Ok(2048)
            },
        )
        .unwrap();
        assert_eq!(found, Some(6154));
    }
    #[test]
    fn rejects_incomplete_pes_and_mismatched_nav() {
        let mut sectors = [nav(0), packet(0x80), nav(2), packet(0x81)];
        sectors[3][4..6].copy_from_slice(&u16::MAX.to_be_bytes());
        assert!(run(&sectors, &[cell()], 0x80, 4).is_err());
        sectors[3] = packet(0x81);
        sectors[2][0x422] = 2;
        assert!(run(&sectors, &[cell()], 0x80, 4).is_err());
        assert!(
            locate(
                &[cell()],
                AudioPacket::Private(0x80),
                &mut [0; 2048],
                &mut vec![0; MAX_UNIT_BYTES],
                |_, _| Ok(3)
            )
            .is_err()
        );
    }
    #[test]
    fn embedded_private_start_code_is_not_an_audio_packet() {
        let mut sectors = [nav(0), packet(0x80), nav(2), packet(0x81)];
        sectors[3] = [0; 2048];
        sectors[3][..9].copy_from_slice(&[0, 0, 1, 0xe0, 7, 0xfa, 0x80, 0, 0]);
        sectors[3][32..42].copy_from_slice(&[0, 0, 1, 0xbd, 0, 4, 0x80, 0, 0, 0x80]);
        assert_eq!(run(&sectors, &[cell()], 0x80, 4).unwrap().0, Some(2058));
    }
}
