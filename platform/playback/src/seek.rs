//! Bounded seek metadata and restart planning. Sources: docs/SEEKING.md.
//! Platforms supply sector reads, cancellation, and storage policy.
use crate::overlay::Assembly;
use dvd_p4_dvd_ifo::Cell;
use dvd_p4_dvd_menu::nav::Nav;
use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};
use dvd_p4_mpeg2::{StartCodeUnitAssembler, parse_group_header};
use std::io;
fn invalid(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("seek index {e:?}"))
}
pub struct Entry {
    pub sector: u32,
    pub start: u64,
    end: u64,
    es: u64,
    sequence: bool,
    safe: Option<bool>,
    clean_spu: bool,
}
pub struct Subtitle<B> {
    pub sector: u32,
    pub pts: u64,
    pub stream: u8,
    pub bytes: B,
}
/// Platform-owned retained index data. Implementations must append records in
/// order and preserve their contents until explicitly cleared.
pub trait Storage {
    type Bytes: AsRef<[u8]>;
    fn entries(&self) -> &[Entry];
    fn entries_mut(&mut self) -> &mut [Entry];
    fn subtitles(&self) -> &[Subtitle<Self::Bytes>];
    /// # Errors
    /// Returns allocation or capacity errors without appending a record.
    fn push_entry(&mut self, entry: Entry) -> io::Result<()>;
    /// # Errors
    /// Returns allocation or capacity errors without appending a record.
    fn push_subtitle(
        &mut self,
        sector: u32,
        pts: u64,
        stream: u8,
        bytes: Vec<u8>,
    ) -> io::Result<()>;
    fn clear_subtitles(&mut self);
}

/// Default storage for host playback.
#[derive(Default)]
pub struct HeapStorage {
    entries: Vec<Entry>,
    subtitles: Vec<Subtitle<Vec<u8>>>,
}
impl Storage for HeapStorage {
    type Bytes = Vec<u8>;
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn entries_mut(&mut self) -> &mut [Entry] {
        &mut self.entries
    }
    fn subtitles(&self) -> &[Subtitle<Vec<u8>>] {
        &self.subtitles
    }
    fn push_entry(&mut self, entry: Entry) -> io::Result<()> {
        self.entries.try_reserve(1).map_err(io::Error::other)?;
        self.entries.push(entry);
        Ok(())
    }
    fn push_subtitle(
        &mut self,
        sector: u32,
        pts: u64,
        stream: u8,
        bytes: Vec<u8>,
    ) -> io::Result<()> {
        self.subtitles.try_reserve(1).map_err(io::Error::other)?;
        self.subtitles.push(Subtitle {
            sector,
            pts,
            stream,
            bytes,
        });
        Ok(())
    }
    fn clear_subtitles(&mut self) {
        self.subtitles.clear();
    }
}

pub struct Index<S = HeapStorage> {
    storage: S,
    fast: bool,
}
impl<S: Storage> Index<S> {
    /// Target and returned tick use the 720 kHz presentation clock.
    #[must_use]
    pub fn plan(&self, target: u64) -> Option<(u64, Option<&Entry>)> {
        let first = self.storage.entries().first()?;
        let last = self.storage.entries().last()?;
        let tick = RouteBounds {
            first: first.start * 8,
            last: last.end.saturating_sub(9_000).max(last.start) * 8,
        }
        .clamp(target);
        let anchor =
            self.fast
                .then(|| {
                    self.storage.entries().iter().rev().find(|e| {
                        e.safe == Some(true) && e.start <= (tick / 8).saturating_sub(90_000)
                    })
                })
                .flatten();
        Some((tick, anchor))
    }
}

impl<S: Storage> Index<S> {
    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.storage.entries().len()
    }
    #[must_use]
    pub const fn fast_enabled(&self) -> bool {
        self.fast
    }
    #[must_use]
    pub fn has_fast_anchor(&self) -> bool {
        self.fast
            && self
                .storage
                .entries()
                .iter()
                .skip(1)
                .any(|e| e.safe == Some(true))
    }
    pub fn subtitles_before(&self, sector: u32) -> impl Iterator<Item = (u64, u8, &[u8])> {
        self.storage
            .subtitles()
            .iter()
            .filter(move |spu| spu.sector < sector)
            .map(|spu| (spu.pts, spu.stream, spu.bytes.as_ref()))
    }
}

/// Platform-selected scan bounds. Defaults match local host playback.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub entries: usize,
    pub subtitle_bytes: usize,
    pub video_unit_bytes: usize,
    pub read_sectors: usize,
    /// Bit mask of physical SPU streams retained for restart.
    pub subtitle_streams: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: 65_536,
            subtitle_bytes: 16 * 1024 * 1024,
            video_unit_bytes: 4 * 1024 * 1024,
            read_sectors: 32,
            subtitle_streams: u32::MAX,
        }
    }
}

/// Scans complete sectors without reconstructing audio or video.
/// `read` may return fewer complete sectors than requested, but never zero.
/// # Errors
/// Returns read, cancellation, syntax, route, and resource-limit errors.
#[allow(clippy::too_many_lines)] // Keep sector, PS, and ES boundary state in one bounded scan.
pub fn build(
    cells: &[Cell],
    limits: Limits,
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Index> {
    build_in(cells, limits, HeapStorage::default(), read, poll)
}

/// Scans into empty platform-owned retained storage.
/// # Errors
/// Returns read, cancellation, syntax, route, storage, and resource-limit errors.
#[allow(clippy::too_many_lines)]
pub fn build_in<S: Storage>(
    cells: &[Cell],
    limits: Limits,
    storage: S,
    mut read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    mut poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Index<S>> {
    if !storage.entries().is_empty() || !storage.subtitles().is_empty() {
        return Err(invalid("nonempty scan storage"));
    }
    if limits.entries == 0
        || limits.entries > 65_536
        || limits.subtitle_bytes > 16 * 1024 * 1024
        || !(4..=4 * 1024 * 1024).contains(&limits.video_unit_bytes)
        || !(1..=32).contains(&limits.read_sectors)
    {
        return Err(invalid("invalid scan limits"));
    }
    let mut index = Index {
        storage,
        fast: true,
    };
    let mut storage = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut storage);
    let mut units = StartCodeUnitAssembler::new(limits.video_unit_bytes);
    let mut assemblies: [Assembly; 32] = std::array::from_fn(|_| Assembly::default());
    let mut saved_bytes = 0_usize;
    let mut input = vec![0; limits.read_sectors * 2048];
    let mut video_offset = 0_u64;
    for cell in cells {
        let mut sector = u64::from(cell.first_sector.0);
        while sector <= u64::from(cell.last_sector.0) {
            poll()?;
            let requested = usize::try_from(
                (u64::from(cell.last_sector.0) + 1 - sector).min(limits.read_sectors as u64),
            )
            .map_err(invalid)?
                * 2048;
            let bytes = read(
                u32::try_from(sector).map_err(invalid)?,
                &mut input[..requested],
            )?;
            if bytes == 0 || bytes > requested || !bytes.is_multiple_of(2048) {
                return Err(invalid("invalid sector read length"));
            }
            for (n, block) in input[..bytes].as_chunks::<2048>().0.iter().enumerate() {
                let absolute = u32::try_from(sector + n as u64).map_err(invalid)?;
                if let Some(nav) = Nav::sector(block).map_err(invalid)? {
                    if nav.sector != absolute
                        || nav.end_sector > cell.last_sector.0
                        || nav.vob != cell.vob_id
                        || nav.cell != cell.cell_id
                    {
                        return Err(invalid("NAV/IFO mismatch"));
                    }
                    if nav.end <= nav.start
                        || index
                            .storage
                            .entries()
                            .last()
                            .is_some_and(|e| e.start >= u64::from(nav.start))
                    {
                        return Err(invalid("non-monotonic NAV time"));
                    }
                    if index.storage.entries().len() >= limits.entries {
                        return Err(invalid("entry limit"));
                    }
                    index.storage.push_entry(Entry {
                        sector: absolute,
                        start: u64::from(nav.start),
                        end: u64::from(nav.end),
                        es: video_offset,
                        sequence: false,
                        safe: None,
                        clean_spu: assemblies.iter().all(|a| a.finish().is_ok()),
                    })?;
                }
                let mut used = 0;
                while used < block.len() {
                    let progress = parser.push(&block[used..]);
                    used += progress.consumed;
                    match progress.status {
                        Status::NeedInput => break,
                        Status::Error(e) => return Err(invalid(e)),
                        Status::Event(Event::Video { payload, .. }) => {
                            units
                                .push(payload, |unit| {
                                    if unit.start_code.code == 0xb2
                                        && unit.payload.starts_with(b"CC")
                                    {
                                        index.fast = false;
                                    }
                                    let at = index
                                        .storage
                                        .entries()
                                        .partition_point(|e| e.es <= unit.start_code.prefix_offset);
                                    if let Some(entry) = at
                                        .checked_sub(1)
                                        .and_then(|i| index.storage.entries_mut().get_mut(i))
                                    {
                                        if unit.start_code.code == 0xb3 {
                                            entry.sequence = true;
                                        }
                                        if unit.start_code.code == 0xb8 && entry.safe.is_none() {
                                            entry.safe = Some(
                                                entry.sequence
                                                    && entry.clean_spu
                                                    && parse_group_header(unit)
                                                        .is_ok_and(|g| g.closed_gop),
                                            );
                                        }
                                    }
                                })
                                .map_err(invalid)?;
                            video_offset += payload.len() as u64;
                        }
                        Status::Event(Event::PrivateStream1 {
                            pts_90khz, payload, ..
                        }) => {
                            if let Some(&id) = payload.first().filter(|&&id| {
                                (0x20..=0x3f).contains(&id)
                                    && limits.subtitle_streams & (1 << (id - 0x20)) != 0
                            }) {
                                assemblies[usize::from(id - 0x20)].push(
                                    pts_90khz,
                                    &payload[1..],
                                    |pts, bytes| {
                                        saved_bytes = saved_bytes.saturating_add(bytes.len());
                                        if saved_bytes <= limits.subtitle_bytes {
                                            index
                                                .storage
                                                .push_subtitle(absolute, pts, id, bytes)?;
                                        } else {
                                            index.fast = false;
                                            index.storage.clear_subtitles();
                                        }
                                        Ok(())
                                    },
                                )?;
                            }
                        }
                        Status::Event(_) => (),
                    }
                }
            }
            sector += (bytes / 2048) as u64;
        }
        parser.finish().map_err(invalid)?;
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_subtitle_storage_ignores_unselected_partial_units() {
        let index = build(
            &[cell()],
            Limits {
                subtitle_streams: 1 << 2,
                ..Limits::default()
            },
            |sector, dst| {
                let mut packet = if sector == 10 {
                    // Invalid length in an unselected stream must not create
                    // assembly state or disable an otherwise usable anchor.
                    vec![
                        0, 0, 1, 0xbd, 0, 11, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1, 0x20, 0, 1,
                    ]
                } else {
                    // Complete ten-byte SPU on physical stream 2, PTS zero.
                    vec![
                        0, 0, 1, 0xbd, 0, 19, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1, 0x22, 0, 10, 0, 4,
                        0, 0, 0, 4, 1, 255,
                    ]
                };
                let padding = u16::try_from(2048 - packet.len() - 6).unwrap();
                packet.extend([0, 0, 1, 0xbe]);
                packet.extend(padding.to_be_bytes());
                packet.resize(2048, 0xff);
                dst[..2048].copy_from_slice(&packet);
                Ok(2048)
            },
            || Ok(()),
        )
        .unwrap();
        let saved: Vec<_> = index.subtitles_before(u32::MAX).collect();
        assert_eq!(saved.len(), 2);
        assert!(saved.iter().all(|&(pts, stream, bytes)| pts == 0
            && stream == 0x22
            && bytes == [0, 10, 0, 4, 0, 0, 0, 4, 1, 255]));
        assert!(index.fast_enabled());
    }
    fn cell() -> Cell {
        use dvd_p4_dvd_ifo::VobSector;
        Cell {
            category: 0,
            still_seconds: 0,
            command: 0,
            first_sector: VobSector(10),
            last_vobu_start: VobSector(12),
            last_sector: VobSector(12),
            vob_id: 1,
            cell_id: 1,
        }
    }

    fn nav_sector(sector: u32, start: u32, end: u32) -> [u8; 2048] {
        // Independent PCI/DSI field fixture; sources and offsets: docs/SEEKING.md.
        let mut bytes = [0; 2048];
        bytes[0x26..0x2d].copy_from_slice(&[0, 0, 1, 0xbf, 3, 0xd4, 0]);
        bytes[0x400..0x407].copy_from_slice(&[0, 0, 1, 0xbf, 3, 0xfa, 1]);
        bytes[0x2d..0x31].copy_from_slice(&sector.to_be_bytes());
        bytes[0x39..0x3d].copy_from_slice(&start.to_be_bytes());
        bytes[0x3d..0x41].copy_from_slice(&end.to_be_bytes());
        bytes[0x40b..0x40f].copy_from_slice(&sector.to_be_bytes());
        bytes[0x41f..0x421].copy_from_slice(&1u16.to_be_bytes());
        bytes[0x422] = 1;
        bytes
    }

    #[test]
    fn nav_only_bounds_clamp_without_codec_or_subtitle_storage() {
        let mut polls = 0;
        let bounds = scan_bounds(
            &[cell()],
            |sector, dst| {
                let start = 90_000 + (sector - 10) * 45_000;
                dst[..2048].copy_from_slice(&nav_sector(sector, start, start + 45_000));
                Ok(2048)
            },
            || {
                polls += 1;
                Ok(())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(polls, 3);
        assert_eq!(bounds.clamp(0), 90_000 * 8);
        assert_eq!(bounds.clamp(100_001 * 8), 100_001 * 8);
        assert_eq!(bounds.clamp(u64::MAX), 216_000 * 8);
    }

    #[test]
    fn nav_only_bounds_reject_mismatch_regression_and_bad_reads() {
        for mismatch in [false, true] {
            let result = scan_bounds(
                &[cell()],
                |sector, dst| {
                    let address = if mismatch { sector + 1 } else { sector };
                    dst[..2048].copy_from_slice(&nav_sector(address, 90_000, 135_000));
                    Ok(2048)
                },
                || Ok(()),
            );
            let message = result.unwrap_err().to_string();
            assert!(message.contains(if mismatch {
                "NAV/IFO mismatch"
            } else {
                "non-monotonic NAV time"
            }));
        }
        for bytes in [0, 1, 2047, 8192] {
            assert!(scan_bounds(&[cell()], |_, _| Ok(bytes), || Ok(())).is_err());
        }
        let error = scan_bounds(
            &[cell()],
            |_, _| panic!("read after cancellation"),
            || Err(io::Error::from(io::ErrorKind::Interrupted)),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(
            scan_bounds(
                &[cell()],
                |_, dst| {
                    dst.fill(0);
                    Ok(dst.len())
                },
                || Ok(())
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn partial_sector_reads_advance_without_skipping_input() {
        let mut reads = Vec::new();
        let mut polls = 0;
        let index = build(
            &[cell()],
            Limits::default(),
            |sector, dst| {
                reads.push((sector, dst.len()));
                // Independent PS padding packet fills exactly one DVD sector.
                dst[..6].copy_from_slice(&[0, 0, 1, 0xbe, 7, 0xfa]);
                dst[6..2048].fill(0xff);
                Ok(2048)
            },
            || {
                polls += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(reads, [(10, 6144), (11, 4096), (12, 2048)]);
        assert_eq!(polls, 3);
        assert_eq!(index.entry_count(), 0);
        assert!(index.plan(0).is_none());
    }

    #[test]
    fn invalid_reads_and_cancellation_fail_before_parsing() {
        for bytes in [0, 1, 2047, 6145, 8192] {
            let error = build(&[cell()], Limits::default(), |_, _| Ok(bytes), || Ok(()))
                .err()
                .unwrap();
            assert!(error.to_string().contains("invalid sector read length"));
        }
        let error = build(
            &[cell()],
            Limits::default(),
            |_, _| panic!("read after cancellation"),
            || Err(io::Error::from(io::ErrorKind::Interrupted)),
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        let error = build(
            &[cell()],
            Limits {
                read_sectors: 0,
                ..Limits::default()
            },
            |_, _| panic!("read with invalid limits"),
            || panic!("poll with invalid limits"),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("invalid scan limits"));
    }

    #[test]
    fn plan_clamps_and_uses_only_safe_earlier_entries() {
        let mut index = Index {
            storage: HeapStorage::default(),
            fast: true,
        };
        assert!(index.plan(0).is_none());
        for (n, safe) in [true, false, true, false, true].into_iter().enumerate() {
            let start = 9_000 + n as u64 * 45_000;
            index
                .storage
                .push_entry(Entry {
                    sector: u32::try_from(n + 1).unwrap() * 10,
                    start,
                    end: start + 45_000,
                    es: n as u64 * 1000,
                    sequence: true,
                    safe: Some(safe),
                    clean_spu: true,
                })
                .unwrap();
        }
        let (tick, anchor) = index.plan(0).unwrap();
        assert_eq!(tick, 72_000);
        assert!(anchor.is_none());
        let (tick, anchor) = index.plan(u64::MAX).unwrap();
        assert_eq!(tick, 225_000 * 8);
        assert_eq!(anchor.unwrap().sector, 30);
        assert_eq!(index.plan(170_000 * 8).unwrap().1.unwrap().sector, 10);
        index.fast = false;
        let (tick, anchor) = index.plan(u64::MAX).unwrap();
        assert_eq!(tick, 225_000 * 8);
        assert!(anchor.is_none());
    }
}

/// Validated limits of a sequential route, in 720 kHz presentation ticks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteBounds {
    first: u64,
    last: u64,
}
impl RouteBounds {
    #[must_use]
    pub fn clamp(self, target: u64) -> u64 {
        target.clamp(self.first, self.last)
    }
}

/// Scans NAV timing without retaining a seek index or parsing codec packets.
/// Storage is limited to a 16-sector input buffer and one NAV record.
/// # Errors
/// Rejects invalid reads, mismatched cells, and wrapped or regressing NAV times.
/// Propagates cancellation and I/O errors. An empty NAV route returns `None`.
pub fn scan_bounds(
    cells: &[Cell],
    mut read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    mut poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<RouteBounds>> {
    let mut input = vec![0; 16 * 2048];
    let mut first = None;
    let mut previous = None;
    let mut last = 0;
    for cell in cells {
        let mut sector = u64::from(cell.first_sector.0);
        if cell.first_sector.0 > cell.last_sector.0 {
            return Err(invalid("reversed cell range"));
        }
        while sector <= u64::from(cell.last_sector.0) {
            poll()?;
            let count = usize::try_from((u64::from(cell.last_sector.0) + 1 - sector).min(16))
                .map_err(invalid)?;
            let requested = count * 2048;
            let bytes = read(
                u32::try_from(sector).map_err(invalid)?,
                &mut input[..requested],
            )?;
            if bytes == 0 || bytes > requested || !bytes.is_multiple_of(2048) {
                return Err(invalid("invalid sector read length"));
            }
            for (offset, block) in input[..bytes].as_chunks::<2048>().0.iter().enumerate() {
                if let Some(nav) = Nav::sector(block).map_err(invalid)? {
                    if u64::from(nav.sector) != sector + offset as u64
                        || nav.end_sector > cell.last_sector.0
                        || nav.vob != cell.vob_id
                        || nav.cell != cell.cell_id
                    {
                        return Err(invalid("NAV/IFO mismatch"));
                    }
                    if nav.end <= nav.start || previous.is_some_and(|start| start >= nav.start) {
                        return Err(invalid("non-monotonic NAV time"));
                    }
                    first.get_or_insert(u64::from(nav.start) * 8);
                    previous = Some(nav.start);
                    last = u64::from(nav.end.saturating_sub(9_000).max(nav.start)) * 8;
                }
            }
            sector += (bytes / 2048) as u64;
        }
    }
    Ok(first.map(|first| RouteBounds { first, last }))
}
