//! Platform storage and drive access for shared seek planning.
use super::*;
use crate::psram::PsramArray;
use dvd_p4_playback::seek::{self, Entry, NavLookup, Storage, Subtitle};

struct SeekStorage {
    entries: PsramArray<Entry>,
    subtitles: PsramArray<Subtitle<PsramBuffer>>,
}
impl SeekStorage {
    fn new(entries: usize, subtitles: usize) -> io::Result<Self> {
        Ok(Self {
            entries: PsramArray::try_allocate(entries).map_err(io::Error::other)?,
            subtitles: PsramArray::try_allocate(subtitles).map_err(io::Error::other)?,
        })
    }
}
impl Storage for SeekStorage {
    type Bytes = PsramBuffer;
    fn entries(&self) -> &[Entry] {
        self.entries.as_ref()
    }
    fn entries_mut(&mut self) -> &mut [Entry] {
        self.entries.as_mut()
    }
    fn subtitles(&self) -> &[Subtitle<PsramBuffer>] {
        self.subtitles.as_ref()
    }
    fn push_entry(&mut self, entry: Entry) -> io::Result<()> {
        self.entries
            .push(entry)
            .map_err(|_| io::Error::other("seek entry capacity"))
    }
    fn push_subtitle(
        &mut self,
        sector: u32,
        pts: u64,
        stream: u8,
        bytes: Vec<u8>,
    ) -> io::Result<()> {
        let mut saved = PsramBuffer::try_allocate(bytes.len()).map_err(io::Error::other)?;
        saved.as_mut().copy_from_slice(&bytes);
        self.subtitles
            .push(Subtitle {
                sector,
                pts,
                stream,
                bytes: saved,
            })
            .map_err(|_| io::Error::other("seek subtitle capacity"))
    }
    fn clear_subtitles(&mut self) {
        self.subtitles.clear();
    }
}

#[derive(Clone, Eq, PartialEq)]
struct CacheKey {
    generation: u64,
    files: [Option<(u32, u64)>; 9],
    cells: Vec<Cell>,
    stream: Option<u8>,
}

/// One retained route index. Device failures and key changes invalidate it.
#[derive(Default)]
pub(super) struct Cache {
    retained: Option<(CacheKey, seek::Index<SeekStorage>)>,
    recent: Option<(CacheKey, NavLookup, Option<u32>)>,
}
impl Cache {
    pub(super) const fn new() -> Self {
        Self {
            retained: None,
            recent: None,
        }
    }
    pub(super) fn clear(&mut self) {
        self.retained = None;
        self.recent = None;
    }
}

#[derive(Default)]
pub(super) struct DecodeStart {
    pub(super) tick: Option<u64>,
    pub(super) audio_end: Option<u64>,
    pub(super) subtitles: SubtitleState,
}

#[derive(Clone, Copy, Default)]
pub(super) struct LocalOptions {
    pub allow: bool,
    pub map_hint: Option<u32>,
    pub map_rate: Option<u32>,
}
impl From<Option<u64>> for DecodeStart {
    fn from(tick: Option<u64>) -> Self {
        Self {
            tick,
            ..Self::default()
        }
    }
}

pub(super) fn prepare<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    vobs: &[Option<UdfFile>; 9],
    cells: &[Cell],
    requested: Option<u64>,
    route: SubtitleRoute,
    local: LocalOptions,
    cache: &mut Cache,
) -> Result<(DecodeStart, Option<u32>), SessionFailure> {
    let Some(target) = requested else {
        return Ok((DecodeStart::default(), None));
    };
    let key = CacheKey {
        generation: udf.device_mut().transport_mut().media_generation(),
        files: vobs.map(|file| file.map(|file| (file.first_lba.0, file.information_length))),
        cells: cells.to_vec(),
        stream: route.stream,
    };
    if cache
        .recent
        .as_ref()
        .is_some_and(|(saved, _, _)| saved != &key)
        || cache
            .retained
            .as_ref()
            .is_some_and(|(saved, _)| saved != &key)
    {
        cache.clear();
    }
    if local.allow {
        let recent = cache
            .recent
            .as_ref()
            .map(|(_, lookup, rate)| (*lookup, *rate));
        match local_seek(
            udf,
            vobs,
            cells,
            target,
            recent,
            local.map_hint,
            local.map_rate,
        ) {
            Ok(Some(start)) => {
                cache.recent = Some((key.clone(), start.lookup, start.rate));
                log::info!(
                    "playback bounded seek mode={} tick={} sector={} entries={}",
                    start.mode,
                    start.tick,
                    start.sector,
                    start.entries
                );
                return Ok((DecodeStart::from(Some(start.tick)), Some(start.sector)));
            }
            Ok(None) => log::warn!("playback bounded seek has no safe anchor"),
            Err(LocalError::Drive(error)) => return Err(error),
            Err(LocalError::Scan(error)) => {
                log::warn!("playback bounded seek unavailable: {error}");
            }
        }
        cache.recent = None;
    }
    if cache
        .retained
        .as_ref()
        .is_none_or(|(saved, _)| *saved != key)
    {
        cache.clear();
        let limits = seek::Limits {
            entries: 65_536,
            subtitle_bytes: 1024 * 1024,
            video_unit_bytes: 64 * 1024,
            read_sectors: 16,
            subtitle_streams: route.stream.map_or(0, |stream| 1 << stream),
        };
        let mut read_error = None;
        let index = SeekStorage::new(limits.entries, 4096).and_then(|storage| {
            seek::build_in(
                cells,
                limits,
                storage,
                |sector, dst| {
                    let read = locate_vob(
                        vobs.iter()
                            .flatten()
                            .map(|file| file.information_length / 2048),
                        u64::from(sector),
                        (dst.len() / 2048) as u64,
                    )
                    .ok_or_else(|| io::Error::other("seek outside VOB set"))?;
                    let file =
                        vobs[read.file].ok_or_else(|| io::Error::other("missing seek VOB"))?;
                    let bytes = read.blocks as usize * 2048;
                    if let Err(error) = udf.read_file_blocks(file, read.block, &mut dst[..bytes]) {
                        read_error = Some(udf_failure("seek index read", error));
                        return Err(io::Error::other("seek index read failed"));
                    }
                    Ok(bytes)
                },
                || Ok(()),
            )
        });
        if let Some(error) = read_error {
            return Err(error);
        }
        let index = match index {
            Ok(index) => index,
            Err(error) => {
                log::warn!("playback seek index unavailable; full pre-roll: {error}");
                return Ok((
                    resolve_resume_target(udf, vobs, cells, requested)?.into(),
                    None,
                ));
            }
        };
        cache.retained = Some((key, index));
    }
    let (_, index) = cache.retained.as_ref().expect("seek cache installed");
    let (tick, anchor) = index
        .plan(target)
        .ok_or_else(|| SessionFailure::Selection("seek route has no NAV timing".into()))?;
    let mut start = DecodeStart::from(Some(tick));
    let Some(anchor) = anchor else {
        return Ok((start, None));
    };
    start.subtitles.configure(route)?;
    for (pts, stream, bytes) in index.subtitles_before(anchor.sector) {
        // Advance each complete historical unit before appending the next one.
        // This retains the active state without queuing the entire route.
        let mut payload = Vec::with_capacity(bytes.len() + 1);
        payload.push(stream);
        payload.extend_from_slice(bytes);
        start.subtitles.push(Some(pts), &payload)?;
        start.subtitles.advance(pts)?;
    }
    start.subtitles.advance(anchor.start)?;
    log::info!(
        "playback indexed seek tick={tick} sector={} entries={}",
        anchor.sector,
        index.entry_count()
    );
    Ok((start, Some(anchor.sector)))
}

struct LocalStart {
    tick: u64,
    sector: u32,
    entries: usize,
    lookup: NavLookup,
    rate: Option<u32>,
    mode: &'static str,
}

enum LocalError {
    Drive(SessionFailure),
    Scan(io::Error),
}

#[allow(clippy::too_many_lines)] // The forward and mapped paths share the same restart scan.
fn local_seek<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    vobs: &[Option<UdfFile>; 9],
    cells: &[Cell],
    requested: u64,
    recent: Option<(NavLookup, Option<u32>)>,
    map_hint: Option<u32>,
    map_rate: Option<u32>,
) -> Result<Option<LocalStart>, LocalError> {
    let mut drive_error = None;
    let scan = {
        let mut read = |sector: u32, dst: &mut [u8]| -> io::Result<usize> {
            let part = locate_vob(
                vobs.iter()
                    .flatten()
                    .map(|file| file.information_length / 2048),
                u64::from(sector),
                (dst.len() / 2048) as u64,
            )
            .ok_or_else(|| io::Error::other("seek outside VOB set"))?;
            let file = vobs[part.file].ok_or_else(|| io::Error::other("missing seek VOB"))?;
            let bytes = part.blocks as usize * 2048;
            udf.read_file_blocks(file, part.block, &mut dst[..bytes])
                .map_err(|error| {
                    drive_error = Some(udf_failure("bounded seek read", error));
                    io::Error::other("bounded seek drive read failed")
                })?;
            Ok(bytes)
        };
        (|| -> io::Result<Option<LocalStart>> {
            let requested_90 = u32::try_from(requested / 8).unwrap_or(u32::MAX);
            let mut forward = None;
            if let Some((previous, rate)) = recent {
                let estimated = match (rate, map_rate) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                if seek::prefer_forward(previous.before, requested_90, estimated) {
                    let target = u32::try_from(
                        requested.clamp(
                            u64::from(previous.first.start) * 8,
                            u64::from(
                                previous
                                    .last
                                    .end
                                    .saturating_sub(9_000)
                                    .max(previous.last.start),
                            ) * 8,
                        ) / 8,
                    )
                    .map_err(io::Error::other)?;
                    if let Some((before, early)) = seek::find_nav_forward_window(
                        cells,
                        previous.before,
                        target,
                        target.saturating_sub(2 * 90_000),
                        seek::FORWARD_COST_SECTORS,
                        &mut read,
                        || Ok(()),
                    )? {
                        forward = Some((NavLookup { before, ..previous }, early));
                    }
                }
            }
            for seconds in [2_u32, 4, 8, 16] {
                let (lookup, early, mode) = if seconds == 2 {
                    if let Some((lookup, early)) = forward {
                        (lookup, early, "forward")
                    } else {
                        let early_time = requested_90.saturating_sub(seconds * 90_000);
                        let mapped = if let Some(sector) = map_hint {
                            seek::find_nav_from_hint(cells, early_time, sector, &mut read, || {
                                Ok(())
                            })?
                        } else {
                            None
                        };
                        let (lookup, mode) = if let Some(lookup) = mapped {
                            (lookup, "time-map")
                        } else {
                            (
                                seek::find_nav(cells, early_time, &mut read, || Ok(()))?,
                                "binary",
                            )
                        };
                        (lookup, lookup.before, mode)
                    }
                } else {
                    let early_time = requested_90.saturating_sub(seconds * 90_000);
                    let lookup = seek::find_nav(cells, early_time, &mut read, || Ok(()))?;
                    (lookup, lookup.before, "binary")
                };
                let tick = requested.clamp(
                    u64::from(lookup.first.start) * 8,
                    u64::from(lookup.last.end.saturating_sub(9_000).max(lookup.last.start)) * 8,
                );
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
                let target_90 = u32::try_from(tick / 8).map_err(io::Error::other)?;
                let before = if mode == "forward" {
                    lookup.before
                } else {
                    let Some(before) =
                        seek::find_nav_forward(cells, lookup.before, target_90, &mut read, || {
                            Ok(())
                        })?
                    else {
                        return Ok(None);
                    };
                    before
                };
                let at = NavLookup { before, ..lookup };
                let window = seek::nav_window(cells, early, before)?;
                let limits = seek::Limits {
                    entries: 4096,
                    subtitle_bytes: 0,
                    video_unit_bytes: 64 * 1024,
                    read_sectors: 16,
                    subtitle_streams: 0,
                };
                let index = seek::build_in(
                    &window,
                    limits,
                    SeekStorage::new(limits.entries, 1)?,
                    &mut read,
                    || Ok(()),
                )?;
                if let Some(anchor) = index.anchor_before(tick) {
                    return Ok(Some(LocalStart {
                        tick,
                        sector: anchor.sector,
                        entries: index.entry_count(),
                        lookup: at,
                        rate: seek::sectors_per_second(early, before).or(map_rate),
                        mode,
                    }));
                }
                if early.sector == lookup.first.sector {
                    break;
                }
            }
            Ok(None)
        })()
    };
    if let Some(error) = drive_error {
        return Err(LocalError::Drive(error));
    }
    scan.map_err(LocalError::Scan)
}
