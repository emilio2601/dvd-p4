//! Platform storage and drive access for shared seek planning.
use super::*;
use crate::psram::PsramArray;
use dvd_p4_playback::seek::{self, Entry, NavLookup, RestartPolicy, Storage, Subtitle};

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
    pub(super) angles: dvd_p4_playback::angle::Cache,
    retained: Option<(CacheKey, seek::Index<SeekStorage>)>,
    recent: Option<(CacheKey, NavLookup, Option<u32>)>,
}
impl Cache {
    pub(super) const fn new() -> Self {
        Self {
            angles: dvd_p4_playback::angle::Cache::new(),
            retained: None,
            recent: None,
        }
    }
    pub(super) fn clear(&mut self) {
        self.angles.clear();
        self.retained = None;
        self.recent = None;
    }
}

#[derive(Default)]
pub(super) struct DecodeStart {
    pub(super) tick: Option<u64>,
    pub(super) audio_end: Option<u64>,
    pub(super) audio_output_channels: u8,
    pub(super) subtitles: SubtitleState,
}

#[derive(Clone, Copy, Default)]
pub(super) struct LocalOptions {
    pub allow: bool,
    pub map_hints: [Option<u32>; 4],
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

#[allow(clippy::too_many_arguments)] // Reuse caller-owned route and sector storage.
pub(super) fn prepare<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    vobs: &[Option<UdfFile>; 9],
    cells: &[Cell],
    requested: Option<u64>,
    route: SubtitleRoute,
    local: LocalOptions,
    cache: &mut Cache,
    sector_input: &mut [u8],
) -> Result<(DecodeStart, Option<u32>), SessionFailure> {
    let Some(target) = requested else {
        return Ok((DecodeStart::default(), None));
    };
    let mut parser_storage = PsramBuffer::try_allocate(MAX_UNIT_BYTES).map_err(|error| {
        SessionFailure::Media(format!("seek parser storage allocation failed: {error}"))
    })?;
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
        cache.retained = None;
        cache.recent = None;
    }
    if local.allow {
        let restart = RestartPolicy::Live;
        let recent = cache
            .recent
            .as_ref()
            .map(|(_, lookup, rate)| (*lookup, *rate));
        match local_seek(
            udf,
            vobs,
            cells,
            restart.search_tick(target),
            recent,
            local.map_hints,
            local.map_rate,
            sector_input,
            parser_storage.as_mut(),
            &mut cache.angles,
        ) {
            Ok(Some(start)) => {
                cache.recent = Some((key.clone(), start.lookup, start.rate));
                let resume_tick = restart.resume_tick(target, start.lookup);
                log::info!(
                    "playback local seek mode={} tick={} restart_tick={} sector={} entries={}",
                    start.mode.label(),
                    resume_tick,
                    start.tick,
                    start.sector,
                    start.entries
                );
                let mut decode = DecodeStart::from(Some(resume_tick));
                decode.subtitles.configure(route)?;
                return Ok((decode, Some(start.sector)));
            }
            Ok(None) => log::warn!("playback local seek has no safe anchor"),
            Err(LocalError::Drive(error)) => return Err(error),
            Err(LocalError::Scan(error)) => {
                log::warn!("playback local seek unavailable: {error}");
            }
        }
        cache.recent = None;
    }
    if cache
        .retained
        .as_ref()
        .is_none_or(|(saved, _)| *saved != key)
    {
        cache.retained = None;
        cache.recent = None;
        let limits = seek::Limits {
            entries: 65_536,
            subtitle_bytes: 1024 * 1024,
            video_unit_bytes: 64 * 1024,
            read_sectors: 16,
            subtitle_streams: route.stream.map_or(0, |stream| 1 << stream),
            allow_caption_restart: false,
        };
        let mut read_error = None;
        let total = vobs
            .iter()
            .flatten()
            .map(|file| file.information_length / 2048)
            .sum();
        let scan_cells = cache
            .angles
            .spans(cells, total, |sector, dst| {
                let bytes = read_local(udf, vobs, &mut read_error, sector, dst)?;
                if bytes != 2048 {
                    return Err(io::Error::other("short angle NAV"));
                }
                Ok(())
            })
            .map_err(|error| {
                read_error
                    .take()
                    .unwrap_or_else(|| SessionFailure::Selection(format!("angle seek: {error}")))
            })?;
        let index = SeekStorage::new(limits.entries, 4096).and_then(|storage| {
            seek::build_in_with_scratch(
                &scan_cells,
                limits,
                storage,
                parser_storage.as_mut(),
                sector_input,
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
                    resolve_resume_target(udf, vobs, &scan_cells, requested, sector_input)?.into(),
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

enum LocalError {
    Drive(SessionFailure),
    Scan(io::Error),
}

struct LocalIo<'a, 'b, B: PlaybackBackend> {
    udf: &'a mut LinkUdf<'b, B>,
    vobs: &'a [Option<UdfFile>; 9],
    sector_input: &'a mut [u8],
    parser_storage: &'a mut [u8],
    drive_error: Option<SessionFailure>,
    angles: &'a mut dvd_p4_playback::angle::Cache,
}

fn read_local<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    vobs: &[Option<UdfFile>; 9],
    drive_error: &mut Option<SessionFailure>,
    sector: u32,
    dst: &mut [u8],
) -> io::Result<usize> {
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
            *drive_error = Some(udf_failure("local seek read", error));
            io::Error::other("local seek drive read failed")
        })?;
    Ok(bytes)
}

impl<B: PlaybackBackend> seek::LocalSearchOps for LocalIo<'_, '_, B> {
    fn forward(
        &mut self,
        cells: &[Cell],
        from: seek::NavPoint,
        target: u32,
        early: u32,
    ) -> io::Result<Option<(seek::NavPoint, seek::NavPoint)>> {
        let (udf, vobs, drive_error, input) = (
            &mut self.udf,
            self.vobs,
            &mut self.drive_error,
            &mut self.sector_input,
        );
        seek::find_nav_forward_window_with_input(
            cells,
            from,
            target,
            early,
            seek::FORWARD_COST_SECTORS,
            input,
            |sector, dst| read_local(udf, vobs, drive_error, sector, dst),
            || Ok(()),
        )
    }

    fn find_hint(
        &mut self,
        cells: &[Cell],
        early: u32,
        hint: u32,
    ) -> io::Result<Option<NavLookup>> {
        let (udf, vobs, drive_error, input) = (
            &mut self.udf,
            self.vobs,
            &mut self.drive_error,
            &mut self.sector_input,
        );
        seek::find_nav_from_hint_with_input(
            cells,
            early,
            hint,
            input,
            |sector, dst| read_local(udf, vobs, drive_error, sector, dst),
            || Ok(()),
        )
    }

    fn binary(&mut self, cells: &[Cell], early: u32) -> io::Result<NavLookup> {
        let (udf, vobs, drive_error, input) = (
            &mut self.udf,
            self.vobs,
            &mut self.drive_error,
            &mut self.sector_input,
        );
        seek::find_nav_with_input(
            cells,
            early,
            input,
            |sector, dst| read_local(udf, vobs, drive_error, sector, dst),
            || Ok(()),
        )
    }

    fn advance(
        &mut self,
        cells: &[Cell],
        from: seek::NavPoint,
        target: u32,
    ) -> io::Result<Option<seek::NavPoint>> {
        let (udf, vobs, drive_error, input) = (
            &mut self.udf,
            self.vobs,
            &mut self.drive_error,
            &mut self.sector_input,
        );
        seek::find_nav_forward_with_input(
            cells,
            from,
            target,
            input,
            |sector, dst| read_local(udf, vobs, drive_error, sector, dst),
            || Ok(()),
        )
    }

    fn anchor(
        &mut self,
        window: &[Cell],
        target: u64,
        _mode: seek::LocalMode,
    ) -> io::Result<Option<(u32, usize)>> {
        let limits = seek::Limits {
            entries: 4096,
            subtitle_bytes: 0,
            video_unit_bytes: 64 * 1024,
            read_sectors: 16,
            subtitle_streams: 0,
            allow_caption_restart: RestartPolicy::Live.allow_caption_restart(),
        };
        let (udf, vobs, drive_error, input, parser_storage) = (
            &mut self.udf,
            self.vobs,
            &mut self.drive_error,
            &mut self.sector_input,
            &mut self.parser_storage,
        );
        let total = vobs
            .iter()
            .flatten()
            .map(|file| file.information_length / 2048)
            .sum();
        let window = self.angles.spans(window, total, |sector, dst| {
            let bytes = read_local(udf, vobs, drive_error, sector, dst)?;
            if bytes != 2048 {
                return Err(io::Error::other("short angle NAV"));
            }
            Ok(())
        })?;
        let index = seek::build_in_with_scratch(
            &window,
            limits,
            SeekStorage::new(limits.entries, 1)?,
            parser_storage,
            input,
            |sector, dst| read_local(udf, vobs, drive_error, sector, dst),
            || Ok(()),
        )?;
        Ok(index
            .anchor_before(target)
            .map(|anchor| (anchor.sector, index.entry_count())))
    }
}

#[allow(clippy::too_many_arguments)] // Reuse caller-owned search and parser storage.
fn local_seek<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    vobs: &[Option<UdfFile>; 9],
    cells: &[Cell],
    requested: u64,
    recent: Option<(NavLookup, Option<u32>)>,
    map_hints: [Option<u32>; 4],
    map_rate: Option<u32>,
    sector_input: &mut [u8],
    parser_storage: &mut [u8],
    angles: &mut dvd_p4_playback::angle::Cache,
) -> Result<Option<seek::LocalStart>, LocalError> {
    let mut io = LocalIo {
        angles,
        udf,
        vobs,
        sector_input,
        parser_storage,
        drive_error: None,
    };
    let result = seek::search_local(
        cells,
        requested,
        recent,
        map_rate,
        |_, seconds| {
            [2, 4, 8, 16]
                .iter()
                .position(|&value| value == seconds)
                .and_then(|index| map_hints[index])
        },
        &mut io,
    );
    if let Some(error) = io.drive_error {
        return Err(LocalError::Drive(error));
    }
    result.map_err(LocalError::Scan)
}
