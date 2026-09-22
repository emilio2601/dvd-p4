//! Platform storage and drive access for shared seek planning.
use super::*;
use crate::psram::PsramArray;
use dvd_p4_playback::seek::{self, Entry, Storage, Subtitle};

struct SeekStorage {
    entries: PsramArray<Entry>,
    subtitles: PsramArray<Subtitle<PsramBuffer>>,
}
impl SeekStorage {
    fn new(entries: usize) -> io::Result<Self> {
        Ok(Self {
            entries: PsramArray::try_allocate(entries).map_err(io::Error::other)?,
            subtitles: PsramArray::try_allocate(4096).map_err(io::Error::other)?,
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

#[derive(Eq, PartialEq)]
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
}
impl Cache {
    pub(super) const fn new() -> Self {
        Self { retained: None }
    }
    pub(super) fn clear(&mut self) {
        self.retained = None;
    }
}

#[derive(Default)]
pub(super) struct DecodeStart {
    pub(super) tick: Option<u64>,
    pub(super) audio_end: Option<u64>,
    pub(super) subtitles: SubtitleState,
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
        let index = SeekStorage::new(limits.entries).and_then(|storage| {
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
