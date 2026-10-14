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

    /// Reports whether all selected subpicture units ended before this NAV.
    #[must_use]
    pub fn clean_at(&self, sector: u32) -> bool {
        self.storage
            .entries()
            .iter()
            .any(|entry| entry.sector == sector && entry.clean_spu)
    }

    /// Finds a restart point without treating a local scan as route bounds.
    #[must_use]
    pub fn anchor_before(&self, target: u64) -> Option<&Entry> {
        self.fast.then(|| {
            self.storage
                .entries()
                .iter()
                .rev()
                .find(|e| e.safe == Some(true) && e.start <= (target / 8).saturating_sub(90_000))
        })?
    }
}

impl Index {
    /// Makes an empty subtitle history for a route with no selected stream.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            storage: HeapStorage::default(),
            fast: true,
        }
    }
}

/// One NAV point in selected-cell order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NavPoint {
    pub sector: u32,
    pub start: u32,
    pub end: u32,
    pub end_sector: u32,
}

/// First and final NAV points and the latest point at or before `target`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NavLookup {
    pub first: NavPoint,
    pub last: NavPoint,
    pub before: NavPoint,
}

/// Measured P4 crossover for 16-sector drive reads on the test DVD. An
/// estimate can choose a method; the forward reader still has a hard limit.
pub const FORWARD_COST_SECTORS: u32 = 6_500;

/// Chooses a sequential NAV search from a recent point when its estimated
/// sector distance is within the measured forward-read budget.
#[must_use]
pub fn prefer_forward(start: NavPoint, target: u32, sectors_per_second: Option<u32>) -> bool {
    let Some(rate) = sectors_per_second.filter(|&rate| rate > 0) else {
        return false;
    };
    target >= start.start
        && u64::from(target - start.start) * u64::from(rate)
            <= u64::from(FORWARD_COST_SECTORS) * 90_000
}

/// Estimates the local sector rate between two NAV points.
#[must_use]
pub fn sectors_per_second(start: NavPoint, end: NavPoint) -> Option<u32> {
    let sectors = end.sector.checked_sub(start.sector)?;
    let ticks = end.start.checked_sub(start.start)?;
    if sectors == 0 || ticks == 0 {
        return None;
    }
    u32::try_from(u64::from(sectors) * 90_000 / u64::from(ticks)).ok()
}

fn route_len(cells: &[Cell]) -> io::Result<u64> {
    cells.iter().try_fold(0_u64, |total, cell| {
        if cell.first_sector.0 > cell.last_vobu_start.0
            || cell.last_vobu_start.0 > cell.last_sector.0
        {
            return Err(invalid("reversed cell range"));
        }
        total
            .checked_add(u64::from(cell.last_sector.0 - cell.first_sector.0) + 1)
            .ok_or_else(|| invalid("route sector count"))
    })
}

fn route_at(cells: &[Cell], mut rank: u64) -> Option<(&Cell, u32, u64)> {
    for cell in cells {
        let len = u64::from(cell.last_sector.0 - cell.first_sector.0) + 1;
        if rank < len {
            return Some((
                cell,
                cell.first_sector.0.checked_add(u32::try_from(rank).ok()?)?,
                len - rank,
            ));
        }
        rank -= len;
    }
    None
}

fn nav_at(cell: &Cell, sector: u32, block: &[u8; 2048]) -> io::Result<Option<NavPoint>> {
    let Some(nav) = Nav::sector(block).map_err(invalid)? else {
        return Ok(None);
    };
    if nav.sector != sector {
        return Err(invalid("NAV address mismatch"));
    }
    if cell.category & 0x0400 != 0 && (nav.vob != cell.vob_id || nav.cell != cell.cell_id) {
        return Ok(None);
    }
    if nav.sector != sector
        || nav.end_sector > cell.last_sector.0
        || nav.vob != cell.vob_id
        || nav.cell != cell.cell_id
        || nav.end <= nav.start
    {
        return Err(invalid("NAV/IFO mismatch"));
    }
    Ok(Some(NavPoint {
        sector,
        start: nav.start,
        end: nav.end,
        end_sector: nav.end_sector,
    }))
}

/// Finds NAV timing with bounded forward probes around a sector binary search.
/// A probe reads at most 512 sectors to find its next NAV. Returns an error if
/// a probe cannot find a NAV, so the caller can use a complete route scan.
/// `target` is in 90 kHz ticks. The result does not prove codec or overlay
/// restart safety; callers must check those separately.
/// # Errors
/// Rejects malformed NAV data, short reads, route gaps longer than the probe
/// bound, and absent first or final NAV points. Propagates I/O and cancellation.
pub fn find_nav(
    cells: &[Cell],
    target: u32,
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<NavLookup> {
    let mut input = vec![0_u8; 16 * 2048];
    find_nav_with_input(cells, target, &mut input, read, poll)
}

/// Finds NAV timing with caller-owned 16-sector read storage.
/// # Errors
/// Rejects short storage and the same invalid data as [`find_nav`].
pub fn find_nav_with_input(
    cells: &[Cell],
    target: u32,
    input: &mut [u8],
    mut read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    mut poll: impl FnMut() -> io::Result<()>,
) -> io::Result<NavLookup> {
    if input.len() < 16 * 2048 {
        return Err(invalid("NAV input storage"));
    }
    let total = route_len(cells)?;
    if total == 0 {
        return Err(invalid("empty route"));
    }
    let mut probe = |mut rank: u64, limit: u64| -> io::Result<(u64, NavPoint)> {
        let stop = total.min(rank.saturating_add(limit));
        while rank < stop {
            poll()?;
            let (cell, sector, remaining) =
                route_at(cells, rank).ok_or_else(|| invalid("route rank"))?;
            let count = (stop - rank).min(remaining).min(16) as usize;
            let requested = count * 2048;
            let bytes = read(sector, &mut input[..requested])?;
            if bytes == 0 || bytes > requested || !bytes.is_multiple_of(2048) {
                return Err(invalid("invalid sector read length"));
            }
            for (offset, block) in input[..bytes].as_chunks::<2048>().0.iter().enumerate() {
                if let Some(point) = nav_at(
                    cell,
                    sector + u32::try_from(offset).map_err(invalid)?,
                    block,
                )? {
                    return Ok((rank + offset as u64, point));
                }
            }
            rank += (bytes / 2048) as u64;
        }
        Err(invalid("NAV probe limit"))
    };
    let first = probe(0, 1)?.1;
    let final_cell = cells.last().ok_or_else(|| invalid("empty route"))?;
    let final_rank = total - 1 - u64::from(final_cell.last_sector.0 - final_cell.last_vobu_start.0);
    let last = probe(final_rank, 1)?.1;
    if last.start < first.start || last.end <= first.start {
        return Err(invalid("non-monotonic NAV time"));
    }
    let mut low = 0;
    let mut high = final_rank + 1;
    let mut before = first;
    while low < high {
        let middle = low + (high - low) / 2;
        let (rank, point) = probe(middle, 512)?;
        if point.start <= target {
            if point.start >= before.start {
                before = point;
            }
            low = rank + 1;
        } else {
            high = middle;
        }
    }
    Ok(NavLookup {
        first,
        last,
        before,
    })
}

/// Uses an IFO time-map sector only after checking that it is a NAV point in
/// the selected route and that its time precedes `target`. The caller uses
/// binary search if this optional hint cannot be verified.
/// # Errors
/// Propagates drive and cancellation errors.
pub fn find_nav_from_hint(
    cells: &[Cell],
    target: u32,
    hint: u32,
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<NavLookup>> {
    let mut input = vec![0_u8; 16 * 2048];
    find_nav_from_hint_with_input(cells, target, hint, &mut input, read, poll)
}

/// Uses a NAV hint with caller-owned 16-sector read storage.
/// # Errors
/// Rejects short storage and the same invalid data as [`find_nav_from_hint`].
pub fn find_nav_from_hint_with_input(
    cells: &[Cell],
    target: u32,
    hint: u32,
    input: &mut [u8],
    mut read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    mut poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<NavLookup>> {
    if input.len() < 16 * 2048 {
        return Err(invalid("NAV input storage"));
    }
    let Some(hint_cell) = cells
        .iter()
        .find(|cell| (cell.first_sector.0..=cell.last_sector.0).contains(&hint))
    else {
        return Ok(None);
    };
    let Some(first_cell) = cells.first() else {
        return Ok(None);
    };
    let Some(last_cell) = cells.last() else {
        return Ok(None);
    };
    let mut block = [0_u8; 2048];
    let (first, last, hinted) = {
        let mut point = |cell: &Cell, sector: u32| -> io::Result<Option<NavPoint>> {
            poll()?;
            if read(sector, &mut block)? != 2048 {
                return Err(invalid("invalid NAV hint read length"));
            }
            Ok(nav_at(cell, sector, &block).ok().flatten())
        };
        let Some(first) = point(first_cell, first_cell.first_sector.0)? else {
            return Ok(None);
        };
        let Some(last) = point(last_cell, last_cell.last_vobu_start.0)? else {
            return Ok(None);
        };
        let Some(hinted) = point(hint_cell, hint)? else {
            return Ok(None);
        };
        (first, last, hinted)
    };
    if first.start > hinted.start || hinted.start > target || hinted.start > last.start {
        return Ok(None);
    }
    let Some(before) = find_nav_forward_bounded_with_input(
        cells,
        hinted,
        target,
        FORWARD_COST_SECTORS,
        input,
        read,
        poll,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(NavLookup {
        first,
        last,
        before,
    }))
}

/// Reads forward from a known NAV point to the VOBU at or before `target`.
/// The caller can use binary search when the 32,768-sector budget is spent.
/// # Errors
/// Rejects invalid reads or NAV/IFO mismatches and propagates I/O failures.
pub fn find_nav_forward(
    cells: &[Cell],
    start: NavPoint,
    target: u32,
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<NavPoint>> {
    find_nav_forward_bounded(cells, start, target, 32_768, read, poll)
}

/// Reads forward with caller-owned 16-sector read storage.
/// # Errors
/// Rejects short storage and the same invalid data as [`find_nav_forward`].
pub fn find_nav_forward_with_input(
    cells: &[Cell],
    start: NavPoint,
    target: u32,
    input: &mut [u8],
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<NavPoint>> {
    find_nav_forward_bounded_with_input(cells, start, target, 32_768, input, read, poll)
}

/// Searches forward with a caller-selected sector budget.
/// # Errors
/// Rejects invalid reads or NAV/IFO mismatches and propagates I/O failures.
pub fn find_nav_forward_bounded(
    cells: &[Cell],
    start: NavPoint,
    target: u32,
    max_sectors: u32,
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<NavPoint>> {
    let mut input = vec![0_u8; 16 * 2048];
    find_nav_forward_bounded_with_input(cells, start, target, max_sectors, &mut input, read, poll)
}

/// Searches forward with caller-owned 16-sector read storage.
/// # Errors
/// Rejects short storage and the same invalid data as [`find_nav_forward_bounded`].
pub fn find_nav_forward_bounded_with_input(
    cells: &[Cell],
    start: NavPoint,
    target: u32,
    max_sectors: u32,
    input: &mut [u8],
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<NavPoint>> {
    Ok(find_nav_forward_window_with_input(
        cells,
        start,
        target,
        start.start,
        max_sectors,
        input,
        read,
        poll,
    )?
    .map(|(before, _)| before))
}

/// Finds the target NAV and an earlier NAV in one bounded forward read.
/// `early_target` must be at or before `target`.
/// # Errors
/// Rejects invalid reads and NAV/IFO mismatches; propagates I/O failures.
pub fn find_nav_forward_window(
    cells: &[Cell],
    start: NavPoint,
    target: u32,
    early_target: u32,
    max_sectors: u32,
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<(NavPoint, NavPoint)>> {
    let mut input = vec![0_u8; 16 * 2048];
    find_nav_forward_window_with_input(
        cells,
        start,
        target,
        early_target,
        max_sectors,
        &mut input,
        read,
        poll,
    )
}

/// Finds the target and earlier NAV with caller-owned 16-sector read storage.
/// # Errors
/// Rejects short storage and the same invalid data as [`find_nav_forward_window`].
#[allow(clippy::too_many_arguments)] // Keep caller-owned read storage and callbacks explicit.
pub fn find_nav_forward_window_with_input(
    cells: &[Cell],
    start: NavPoint,
    target: u32,
    early_target: u32,
    max_sectors: u32,
    input: &mut [u8],
    mut read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    mut poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<(NavPoint, NavPoint)>> {
    if max_sectors == 0 || max_sectors > 32_768 {
        return Err(invalid("invalid forward sector limit"));
    }
    if target < start.start || early_target > target {
        return Ok(None);
    }
    if input.len() < 16 * 2048 {
        return Err(invalid("NAV input storage"));
    }
    let mut scanned = 0_u32;
    let mut before = start;
    let mut early = start;
    let mut started = false;
    for cell in cells {
        if !started && !(cell.first_sector.0..=cell.last_sector.0).contains(&start.sector) {
            continue;
        }
        let mut sector = if started {
            cell.first_sector.0
        } else {
            start.sector
        };
        started = true;
        while sector <= cell.last_sector.0 {
            if scanned >= max_sectors {
                return Ok(None);
            }
            poll()?;
            let count = (cell.last_sector.0 - sector + 1)
                .min(16)
                .min(max_sectors - scanned) as usize;
            let requested = count * 2048;
            let bytes = read(sector, &mut input[..requested])?;
            if bytes == 0 || bytes > requested || !bytes.is_multiple_of(2048) {
                return Err(invalid("invalid sector read length"));
            }
            for (n, block) in input[..bytes].as_chunks::<2048>().0.iter().enumerate() {
                if let Some(point) =
                    nav_at(cell, sector + u32::try_from(n).map_err(invalid)?, block)?
                {
                    if point.start > target {
                        return Ok(Some((before, early)));
                    }
                    if point.start < before.start {
                        return Err(invalid("non-monotonic NAV time"));
                    }
                    before = point;
                    if point.start <= early_target {
                        early = point;
                    }
                }
            }
            let advance = u32::try_from(bytes / 2048).map_err(invalid)?;
            scanned += advance;
            if advance > cell.last_sector.0 - sector {
                break;
            }
            sector += advance;
        }
    }
    started
        .then_some((before, early))
        .map_or(Ok(None), |(last, early)| {
            if last.end > target {
                Ok(Some((last, early)))
            } else {
                Ok(None)
            }
        })
}

/// Selects the route sectors from one NAV start through another VOBU end.
/// # Errors
/// Rejects points outside the route or a reversed window.
pub fn nav_window(cells: &[Cell], first: NavPoint, last: NavPoint) -> io::Result<Vec<Cell>> {
    let mut result = Vec::new();
    let mut started = false;
    for cell in cells {
        if !started && (first.sector < cell.first_sector.0 || first.sector > cell.last_sector.0) {
            continue;
        }
        started = true;
        let mut part = *cell;
        if result.is_empty() {
            part.first_sector.0 = first.sector;
        }
        if (cell.first_sector.0..=cell.last_sector.0).contains(&last.end_sector) {
            if last.end_sector < part.first_sector.0 {
                return Err(invalid("reversed NAV window"));
            }
            part.last_sector.0 = last.end_sector;
            part.last_vobu_start.0 = last.sector;
            result.push(part);
            return Ok(result);
        }
        result.push(part);
    }
    Err(invalid("NAV window outside route"))
}

/// Restart state for a time search. Live playback decodes ten seconds of
/// video before the requested time to collect new captions and subpictures.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RestartPolicy {
    #[default]
    Exact,
    Live,
}

impl RestartPolicy {
    const LIVE_PREROLL_TICKS: u64 = 10 * 720_000;

    #[must_use]
    pub const fn search_tick(self, requested: u64) -> u64 {
        match self {
            Self::Exact => requested,
            Self::Live => requested.saturating_sub(Self::LIVE_PREROLL_TICKS),
        }
    }

    #[must_use]
    pub const fn allow_caption_restart(self) -> bool {
        matches!(self, Self::Live)
    }

    #[must_use]
    pub fn resume_tick(self, requested: u64, lookup: NavLookup) -> u64 {
        requested.clamp(
            u64::from(lookup.first.start) * 8,
            u64::from(lookup.last.end.saturating_sub(9_000).max(lookup.last.start)) * 8,
        )
    }
}

/// How a local seek found its NAV position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalMode {
    Forward,
    TimeMap,
    Binary,
}

impl LocalMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Forward => "forward",
            Self::TimeMap => "time-map",
            Self::Binary => "binary",
        }
    }
}

/// A safe local restart found by [`search_local`].
pub struct LocalStart {
    pub tick: u64,
    pub sector: u32,
    pub entries: usize,
    pub lookup: NavLookup,
    pub rate: Option<u32>,
    pub mode: LocalMode,
}

/// Platform reads and storage for one local seek. Each method must validate
/// NAV records with the shared search functions before returning a point.
pub trait LocalSearchOps {
    /// # Errors
    /// Returns a sector-read, NAV, cancellation, or resource error.
    fn forward(
        &mut self,
        cells: &[Cell],
        from: NavPoint,
        target: u32,
        early: u32,
    ) -> io::Result<Option<(NavPoint, NavPoint)>>;

    /// # Errors
    /// Returns a sector-read, NAV, cancellation, or resource error.
    fn find_hint(&mut self, cells: &[Cell], early: u32, hint: u32)
    -> io::Result<Option<NavLookup>>;

    /// # Errors
    /// Returns a sector-read, NAV, cancellation, or resource error.
    fn binary(&mut self, cells: &[Cell], early: u32) -> io::Result<NavLookup>;

    /// # Errors
    /// Returns a sector-read, NAV, cancellation, or resource error.
    fn advance(
        &mut self,
        cells: &[Cell],
        from: NavPoint,
        target: u32,
    ) -> io::Result<Option<NavPoint>>;

    /// # Errors
    /// Returns a sector-read, scan, cancellation, or resource error.
    fn anchor(
        &mut self,
        window: &[Cell],
        target: u64,
        mode: LocalMode,
    ) -> io::Result<Option<(u32, usize)>>;
}

/// Chooses recent, time-map, then binary NAV search. It retries the GOP scan
/// from two, four, eight, and sixteen seconds before the search target.
/// `hint` may return no sector when a time map is unavailable or too costly.
/// # Errors
/// Returns read, NAV, cancellation, scan, and storage errors from `ops`.
pub fn search_local(
    cells: &[Cell],
    target: u64,
    recent: Option<(NavLookup, Option<u32>)>,
    map_rate: Option<u32>,
    mut hint: impl FnMut(u32, u32) -> Option<u32>,
    ops: &mut impl LocalSearchOps,
) -> io::Result<Option<LocalStart>> {
    let target_90 = u32::try_from(target / 8).unwrap_or(u32::MAX);
    let forward = if let Some((previous, recent_rate)) = recent {
        let estimated = match (recent_rate, map_rate) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        if prefer_forward(previous.before, target_90, estimated) {
            let clamped = RestartPolicy::Live.resume_tick(target, previous);
            ops.forward(
                cells,
                previous.before,
                u32::try_from(clamped / 8).map_err(invalid)?,
                u32::try_from(clamped / 8)
                    .map_err(invalid)?
                    .saturating_sub(2 * 90_000),
            )?
            .map(|(before, early)| (NavLookup { before, ..previous }, early))
        } else {
            None
        }
    } else {
        None
    };
    for seconds in [2_u32, 4, 8, 16] {
        let (lookup, early, mode) = if seconds == 2 {
            if let Some((lookup, early)) = forward {
                (lookup, early, LocalMode::Forward)
            } else {
                let early_time = target_90.saturating_sub(seconds * 90_000);
                let mapped = hint(early_time, seconds)
                    .map(|sector| ops.find_hint(cells, early_time, sector))
                    .transpose()?
                    .flatten();
                let (lookup, mode) = if let Some(lookup) = mapped {
                    (lookup, LocalMode::TimeMap)
                } else {
                    (ops.binary(cells, early_time)?, LocalMode::Binary)
                };
                (lookup, lookup.before, mode)
            }
        } else {
            let early_time = target_90.saturating_sub(seconds * 90_000);
            let mapped = hint(early_time, seconds)
                .map(|sector| ops.find_hint(cells, early_time, sector))
                .transpose()?
                .flatten();
            let (lookup, mode) = if let Some(lookup) = mapped {
                (lookup, LocalMode::TimeMap)
            } else {
                (ops.binary(cells, early_time)?, LocalMode::Binary)
            };
            (lookup, lookup.before, mode)
        };
        let tick = RestartPolicy::Live.resume_tick(target, lookup);
        if tick / 8 < u64::from(lookup.first.start) + 90_000 {
            return Ok(Some(LocalStart {
                tick,
                sector: lookup.first.sector,
                entries: 0,
                lookup,
                rate: map_rate,
                mode,
            }));
        }
        let before = if mode == LocalMode::Forward {
            lookup.before
        } else {
            let Some(before) = ops.advance(
                cells,
                lookup.before,
                u32::try_from(tick / 8).map_err(invalid)?,
            )?
            else {
                return Ok(None);
            };
            before
        };
        let window = nav_window(cells, early, before)?;
        if let Some((sector, entries)) = ops.anchor(&window, tick, mode)? {
            return Ok(Some(LocalStart {
                tick,
                sector,
                entries,
                lookup: NavLookup { before, ..lookup },
                rate: sectors_per_second(early, before).or(map_rate),
                mode,
            }));
        }
        if early.sector == lookup.first.sector {
            break;
        }
    }
    Ok(None)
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
    /// Permit a video restart with empty line-21 caption memories.
    pub allow_caption_restart: bool,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: 65_536,
            subtitle_bytes: 16 * 1024 * 1024,
            video_unit_bytes: 4 * 1024 * 1024,
            read_sectors: 32,
            subtitle_streams: u32::MAX,
            allow_caption_restart: false,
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
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Index<S>> {
    if !(1..=32).contains(&limits.read_sectors) {
        return Err(invalid("invalid scan limits"));
    }
    let mut parser_storage = vec![0; MAX_UNIT_BYTES];
    let mut input = vec![0; limits.read_sectors * 2048];
    build_in_with_scratch(
        cells,
        limits,
        storage,
        &mut parser_storage,
        &mut input,
        read,
        poll,
    )
}

/// Scans with caller-owned parser and sector read storage.
/// # Errors
/// Rejects short storage and the same invalid data as [`build_in`].
#[allow(clippy::too_many_lines)]
pub fn build_in_with_scratch<S: Storage>(
    cells: &[Cell],
    limits: Limits,
    storage: S,
    parser_storage: &mut [u8],
    input: &mut [u8],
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
    if parser_storage.len() < MAX_UNIT_BYTES || input.len() < limits.read_sectors * 2048 {
        return Err(invalid("scan scratch storage"));
    }
    let mut index = Index {
        storage,
        fast: true,
    };
    let mut parser = ProgramStreamParser::new(parser_storage);
    let mut units = StartCodeUnitAssembler::new(limits.video_unit_bytes);
    let mut assemblies: [Assembly; 32] = std::array::from_fn(|_| Assembly::default());
    let mut saved_bytes = 0_usize;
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
                                    if !limits.allow_caption_restart
                                        && unit.start_code.code == 0xb2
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
                                                    && parse_group_header(unit).is_ok(),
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
    fn interleaved_probes_ignore_other_angles_but_validate_addresses() {
        let mut selected = cell();
        selected.category = 0x5c00;
        let mut foreign = nav_sector(11, 90_000, 180_000);
        foreign[0x422] = 2;
        assert!(nav_at(&selected, 11, &foreign).unwrap().is_none());
        assert!(nav_at(&cell(), 11, &foreign).is_err());
        assert!(nav_at(&selected, 12, &foreign).is_err());
        let first = nav_at(&selected, 10, &nav_sector(10, 0, 90_000))
            .unwrap()
            .unwrap();
        let window = nav_window(&[selected], first, first).unwrap();
        assert_eq!(window[0].last_vobu_start.0, 10);
        assert_eq!(window[0].last_sector.0, 10);
    }

    #[test]
    fn live_caption_restart_keeps_local_video_search_available() {
        let scan = |allow_caption_restart| {
            build(
                &[cell()],
                Limits {
                    subtitle_streams: 0,
                    allow_caption_restart,
                    ..Limits::default()
                },
                |sector, dst| {
                    let mut block = [0; 2048];
                    if sector == 11 {
                        let video = [0, 0, 1, 0xb2, b'C', b'C', 1, 0xf8, 0, 0, 1, 0, 0, 0];
                        let length = u16::try_from(3 + 5 + video.len()).unwrap();
                        let mut packet = vec![0, 0, 1, 0xe0];
                        packet.extend_from_slice(&length.to_be_bytes());
                        packet.extend_from_slice(&[0x80, 0x80, 5, 0x21, 0, 5, 0xbf, 0x21]);
                        packet.extend_from_slice(&video);
                        let padding = u16::try_from(2048 - packet.len() - 6).unwrap();
                        packet.extend([0, 0, 1, 0xbe]);
                        packet.extend(padding.to_be_bytes());
                        packet.resize(2048, 0xff);
                        block.copy_from_slice(&packet);
                    } else {
                        block[..6].copy_from_slice(&[0, 0, 1, 0xbe, 7, 0xfa]);
                        block[6..].fill(0xff);
                    }
                    dst[..2048].copy_from_slice(&block);
                    Ok(2048)
                },
                || Ok(()),
            )
            .unwrap()
        };
        assert!(!scan(false).fast_enabled());
        assert!(scan(true).fast_enabled());
    }

    #[test]
    fn live_restart_searches_ten_seconds_early() {
        let requested = 60 * 60 * 720_000;
        assert_eq!(
            RestartPolicy::Live.search_tick(requested),
            requested - 10 * 720_000
        );
        assert_eq!(RestartPolicy::Live.search_tick(5 * 720_000), 0);
        assert_eq!(RestartPolicy::Exact.search_tick(requested), requested);
        assert!(RestartPolicy::Live.allow_caption_restart());
        assert!(!RestartPolicy::Exact.allow_caption_restart());
    }

    #[test]
    fn local_planner_retries_an_earlier_window_after_an_unsafe_anchor() {
        struct Mock {
            probes: Vec<u32>,
            scans: usize,
        }
        impl LocalSearchOps for Mock {
            fn forward(
                &mut self,
                _: &[Cell],
                _: NavPoint,
                _: u32,
                _: u32,
            ) -> io::Result<Option<(NavPoint, NavPoint)>> {
                panic!("no recent NAV point")
            }
            fn find_hint(&mut self, _: &[Cell], _: u32, _: u32) -> io::Result<Option<NavLookup>> {
                panic!("no time-map hint")
            }
            fn binary(&mut self, _: &[Cell], early: u32) -> io::Result<NavLookup> {
                self.probes.push(early);
                let before = NavPoint {
                    sector: 20 + early / 90_000,
                    start: early,
                    end: early + 90_000,
                    end_sector: 20 + early / 90_000,
                };
                Ok(NavLookup {
                    first: NavPoint {
                        sector: 10,
                        start: 0,
                        end: 90_000,
                        end_sector: 10,
                    },
                    last: NavPoint {
                        sector: 100,
                        start: 30 * 90_000,
                        end: 31 * 90_000,
                        end_sector: 100,
                    },
                    before,
                })
            }
            fn advance(
                &mut self,
                _: &[Cell],
                _: NavPoint,
                target: u32,
            ) -> io::Result<Option<NavPoint>> {
                Ok(Some(NavPoint {
                    sector: 20 + target / 90_000,
                    start: target,
                    end: target + 90_000,
                    end_sector: 20 + target / 90_000,
                }))
            }
            fn anchor(
                &mut self,
                window: &[Cell],
                _: u64,
                _: LocalMode,
            ) -> io::Result<Option<(u32, usize)>> {
                self.scans += 1;
                Ok((self.scans == 2).then_some((window[0].first_sector.0, 3)))
            }
        }
        let mut route = cell();
        route.last_sector.0 = 100;
        route.last_vobu_start.0 = 100;
        let mut mock = Mock {
            probes: Vec::new(),
            scans: 0,
        };
        let start = search_local(
            &[route],
            20 * 90_000 * 8,
            None,
            None,
            |_, _| None,
            &mut mock,
        )
        .unwrap()
        .unwrap();
        assert_eq!(mock.probes, [18 * 90_000, 16 * 90_000]);
        assert_eq!(mock.scans, 2);
        assert_eq!(start.mode, LocalMode::Binary);
        assert_eq!(start.sector, 36);
        assert_eq!(start.tick, 20 * 90_000 * 8);
    }

    #[test]
    fn binary_nav_lookup_skips_most_of_a_long_route() {
        use dvd_p4_dvd_ifo::VobSector;
        let mut cell = cell();
        cell.first_sector = VobSector(10);
        cell.last_vobu_start = VobSector(99_910);
        cell.last_sector = VobSector(100_009);
        let mut sectors_read = 0;
        let mut input = vec![0; 16 * 2048];
        let lookup = find_nav_with_input(
            &[cell],
            500 * 90_000,
            &mut input,
            |sector, dst| {
                for (n, block) in dst.as_chunks_mut::<2048>().0.iter_mut().enumerate() {
                    let at = sector + u32::try_from(n).unwrap();
                    if (at - 10).is_multiple_of(100) {
                        let second = (at - 10) / 100;
                        *block = nav_sector(at, second * 90_000, (second + 1) * 90_000);
                        block[0x40f..0x413].copy_from_slice(&99_u32.to_be_bytes());
                    } else {
                        block.fill(0);
                    }
                    sectors_read += 1;
                }
                Ok(dst.len())
            },
            || Ok(()),
        )
        .unwrap();
        assert_eq!(lookup.before.sector, 50_010);
        assert_eq!(lookup.first.sector, 10);
        assert_eq!(lookup.last.sector, 99_910);
        assert!(sectors_read < 5_000, "read {sectors_read} sectors");
    }

    #[test]
    fn sector_cost_selects_forward_by_distance() {
        let start = NavPoint {
            sector: 100,
            start: 90_000,
            end: 135_000,
            end_sector: 130,
        };
        assert!(prefer_forward(start, start.start + 15 * 90_000, Some(400)));
        assert!(!prefer_forward(start, start.start + 20 * 90_000, Some(400)));
        assert!(!prefer_forward(start, start.start + 90_000, None));
        assert_eq!(
            sectors_per_second(
                start,
                NavPoint {
                    sector: 500,
                    start: 180_000,
                    end: 225_000,
                    end_sector: 530
                }
            ),
            Some(400)
        );
    }

    #[test]
    fn validated_time_map_hint_finds_target_without_binary_probes() {
        use dvd_p4_dvd_ifo::VobSector;
        let mut cell = cell();
        cell.first_sector = VobSector(10);
        cell.last_vobu_start = VobSector(99_910);
        cell.last_sector = VobSector(100_009);
        let sectors_read = std::cell::Cell::new(0);
        let mut read = |sector: u32, dst: &mut [u8]| {
            for (n, block) in dst.as_chunks_mut::<2048>().0.iter_mut().enumerate() {
                let at = sector + u32::try_from(n).unwrap();
                if (at - 10).is_multiple_of(100) {
                    let second = (at - 10) / 100;
                    *block = nav_sector(at, second * 90_000, (second + 1) * 90_000);
                    block[0x40f..0x413].copy_from_slice(&99_u32.to_be_bytes());
                } else {
                    block.fill(0);
                }
                sectors_read.set(sectors_read.get() + 1);
            }
            Ok(dst.len())
        };
        let lookup = find_nav_from_hint(&[cell], 500 * 90_000, 49_010, &mut read, || Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(lookup.before.sector, 50_010);
        assert!(sectors_read.get() < 2_000);
        assert!(
            find_nav_from_hint(&[cell], 500 * 90_000, 49_011, &mut read, || Ok(()))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn nav_only_bounds_clamp_without_codec_or_subtitle_storage() {
        let mut polls = 0;
        let mut input = vec![0; 16 * 2048];
        let bounds = scan_bounds_with_input(
            &[cell()],
            &mut input,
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
        let limits = Limits::default();
        let mut parser_storage = vec![0; MAX_UNIT_BYTES];
        let mut input = vec![0; limits.read_sectors * 2048];
        let index = build_in_with_scratch(
            &[cell()],
            limits,
            HeapStorage::default(),
            &mut parser_storage,
            &mut input,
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
    read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<RouteBounds>> {
    let mut input = vec![0; 16 * 2048];
    scan_bounds_with_input(cells, &mut input, read, poll)
}

/// Scans route NAV timing with caller-owned 16-sector read storage.
/// # Errors
/// Rejects short storage and the same invalid data as [`scan_bounds`].
pub fn scan_bounds_with_input(
    cells: &[Cell],
    input: &mut [u8],
    mut read: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
    mut poll: impl FnMut() -> io::Result<()>,
) -> io::Result<Option<RouteBounds>> {
    if input.len() < 16 * 2048 {
        return Err(invalid("NAV input storage"));
    }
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
