//! Local headless decoding of an IFO-selected chapter range.
#[path = "dvd_clock.rs"]
mod clock;
use std::{
    collections::VecDeque,
    error::Error,
    ffi::OsString,
    io::{self, Write},
    time::Instant,
};

use crate::dvd_audio::{Audio, AudioOutput};
use dvd_p4_dvd_ifo::AudioStream;
use dvd_p4_dvd_ifo::{LinearTitle, TitleSet, VideoManager};
use dvd_p4_host::{
    HostDecodedFrame, HostVideoEvent, IncrementalVideoDecoder, drive::DriveSpec,
    write_visible_frame,
};
use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status, VideoPtsAssociator};
use dvd_p4_mpeg2::{VideoEvent, VideoFormat};
use dvd_p4_playback::vob_route;
use dvd_p4_player_core::{VideoTimeline, VideoTimestamp};
use dvd_p4_udf::{UdfFile, UdfReader};
use sha2::{Digest, Sha256};

use crate::{
    dvd_probe::{read_ifo, vob_files},
    dvd_source::DvdBlockDevice,
};

const PTS_MASK: u64 = (1 << 33) - 1;
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClockSegment {
    pub(crate) output_start: u64,
    pub(crate) offset: u64,
    pub(crate) sector: u32,
}
impl ClockSegment {
    pub(crate) fn native_tick(self, tick: u64) -> u64 {
        tick.wrapping_sub(self.offset * 8) & ((1 << 36) - 1)
    }
}
fn shift_pts(pts: u64, offset: u64) -> u64 {
    pts.wrapping_add(offset) & PTS_MASK
}

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone)]
pub(crate) struct Options {
    pub(crate) source: DriveSpec,
    pub(crate) first_play: bool,
    pub(crate) title: u16,
    pub(crate) audio: u16,
    pub(crate) output: dvd_p4_host::audio::OutputPreference,
    pub(crate) chapter: u16,
    pub(crate) end_chapter: Option<u16>,
}

pub(crate) fn arguments(args: &mut impl Iterator<Item = OsString>) -> Result<Options> {
    let path = args.next().ok_or("missing ISO path")?.into();
    arguments_for_source(DriveSpec::Image(path), args)
}

pub(crate) fn arguments_for_source(
    source: DriveSpec,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<Options> {
    let mut title = None;
    let mut audio = None;
    let mut chapter = None;
    let mut end_chapter = None;
    let mut output = None;
    let mut first_play = false;
    while let Some(flag) = args.next() {
        if flag == "--first-play" {
            if first_play {
                return Err("duplicate first-play option".into());
            }
            first_play = true;
            continue;
        }
        if matches!(flag.to_str(), Some("--stereo" | "--speaker-map")) {
            if output.is_some() {
                return Err("duplicate audio output option".into());
            }
            output = Some(if flag == "--stereo" {
                dvd_p4_host::audio::OutputPreference::Stereo
            } else {
                let value = args.next().ok_or("--speaker-map needs channel labels")?;
                dvd_p4_host::audio::OutputPreference::Surround(
                    value.to_str().ok_or("speaker map is not UTF-8")?.parse()?,
                )
            });
            continue;
        }
        let slot = match flag.to_str() {
            Some("--title") => &mut title,
            Some("--audio") => &mut audio,
            Some("--chapter") => &mut chapter,
            Some("--end-chapter") => &mut end_chapter,
            _ => return Err(format!("unexpected argument {}", flag.to_string_lossy()).into()),
        };
        if slot.is_some() {
            return Err("duplicate selection option".into());
        }
        let value = args.next().ok_or("selection option needs a number")?;
        let number = value
            .to_str()
            .ok_or("selection is not UTF-8")?
            .parse::<u16>()?;
        if number == 0 {
            return Err("title, chapter, and audio numbers start at 1".into());
        }
        *slot = Some(number);
    }
    if first_play && (title.is_some() || chapter.is_some() || end_chapter.is_some()) {
        return Err("first-play cannot select a title or chapter".into());
    }
    let audio = audio.unwrap_or(1);
    if audio > 8 {
        return Err("audio selection must be in 1..=8".into());
    }
    let chapter = chapter.unwrap_or(1);
    if end_chapter.is_some_and(|last| last < chapter) {
        return Err("end chapter precedes start chapter".into());
    }
    Ok(Options {
        source,
        first_play,
        title: title.unwrap_or(1),
        audio,
        output: output.unwrap_or_default(),
        chapter,
        end_chapter,
    })
}

#[derive(Clone, Debug)]
pub(crate) struct AudioTrack {
    pub(crate) number: u16,
    pub(crate) stream: AudioStream,
    pub(crate) language: Option<[u8; 2]>,
}

pub(crate) trait Observer {
    fn startup_stage(&mut self, _stage: &'static str) {}
    fn seek_target(&self) -> Option<u64> {
        None
    }
    fn seek_ready(&mut self, _tick: u64) -> io::Result<()> {
        Ok(())
    }
    fn clock_segment(&mut self, _segment: ClockSegment) -> io::Result<()> {
        Ok(())
    }
    fn reset_captions(&mut self) {}
    fn captions(&mut self, _fields: &[dvd_p4_cea608::Field]) {}
    fn nav(&mut self, _nav: dvd_p4_dvd_menu::nav::Nav) -> io::Result<()> {
        Ok(())
    }
    fn subpicture(&mut self, _pts: Option<u64>, _payload: &[u8]) -> io::Result<()> {
        Ok(())
    }
    fn output_channels(&self) -> u8 {
        2
    }
    fn tracks(&mut self, _tracks: Vec<AudioTrack>) -> io::Result<()> {
        Ok(())
    }
    fn poll(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn opened(&mut self, _chapters: u16) -> io::Result<()> {
        Ok(())
    }
    fn format(&mut self, _format: VideoFormat) -> io::Result<()> {
        Ok(())
    }
    fn video(
        &mut self,
        _frame: HostDecodedFrame,
        _pts: VideoTimestamp,
        _chapter: u16,
    ) -> io::Result<()> {
        Ok(())
    }
    fn audio_finished(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn audio(&mut self, _output: AudioOutput, _samples: &[u8]) -> io::Result<()> {
        Ok(())
    }
}
impl Observer for () {}

pub(crate) fn run(options: &Options) -> Result<()> {
    if options.first_play {
        return Err("--first-play applies only to play".into());
    }
    if options.output != dvd_p4_host::audio::OutputPreference::Auto {
        return Err("--stereo and --speaker-map apply only to play".into());
    }
    decode(options, &mut (), true)
}

fn audio_tracks<'a>(route: LinearTitle<'a>, set: TitleSet<'a>, selected: u16) -> Vec<AudioTrack> {
    if let Some(audio) = route.audio() {
        println!(
            "audio_track={} codec={:?} packet_id=0x{:02x} source_channels={}",
            selected,
            audio.codec,
            audio.substream_id(),
            audio.channels
        );
    } else {
        println!("audio_track=none");
    }

    (1..=8)
        .filter_map(|number| {
            route
                .audio_track(set, number)
                .ok()
                .map(|(stream, language)| AudioTrack {
                    number,
                    stream,
                    language,
                })
        })
        .collect()
}

pub(crate) fn decode(options: &Options, observer: &mut dyn Observer, hash: bool) -> Result<()> {
    decode_cached(
        options,
        observer,
        hash,
        &mut crate::dvd_seek::Cache::default(),
    )
}
#[allow(clippy::too_many_lines)] // One ordered metadata, demux, and decode path.
pub(crate) fn decode_cached(
    options: &Options,
    observer: &mut dyn Observer,
    hash: bool,
    cache: &mut crate::dvd_seek::Cache,
) -> Result<()> {
    observer.poll()?;
    let started = Instant::now();
    let device = DvdBlockDevice::open(&options.source)?;
    observer.startup_stage("drive open");
    let mut udf = UdfReader::mount(device).map_err(invalid)?;
    observer.startup_stage("source mounted");
    let manager_bytes = read_ifo(&mut udf, "VIDEO_TS.IFO")?;
    let manager = VideoManager::parse(&manager_bytes).map_err(invalid)?;
    if options.title > manager.title_count() {
        let count = manager.title_count();
        let suffix = if count == 1 { "" } else { "s" };
        return Err(format!(
            "title {} does not exist; disc has {count} title{suffix}",
            options.title
        )
        .into());
    }
    let title = manager.title(options.title).map_err(invalid)?;
    let set_bytes = read_ifo(&mut udf, &format!("VTS_{:02}_0.IFO", title.title_set))?;
    let set = TitleSet::parse(&set_bytes).map_err(invalid)?;
    let route = LinearTitle::select_audio(
        title,
        set,
        options.chapter,
        options.end_chapter,
        options.audio,
    )
    .map_err(invalid)?;
    let files = vob_files(&mut udf, title.title_set)?;
    observer.startup_stage("VOB files located");
    let total_sectors: u64 = files
        .iter()
        .map(|file| file.information_length / vob_route::SECTOR_BYTES)
        .sum();
    for n in route.first_cell()..=route.last_cell() {
        if !vob_route::valid_cells(&[route.cell(n).map_err(invalid)?], total_sectors) {
            return Err(format!("cell {n} exceeds the title VOB set").into());
        }
    }
    observer.opened(options.end_chapter.unwrap_or(title.chapters))?;
    println!(
        "title={} vts={} chapter={} end_chapter={} pgc={} first_cell={} last_cell={}",
        options.title,
        title.title_set,
        options.chapter,
        options.end_chapter.unwrap_or(title.chapters),
        route.pgc_number(),
        route.first_cell(),
        route.last_cell()
    );
    let mut scratch = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut scratch);
    let cut_selection = options.end_chapter.is_some_and(|end| end < title.chapters);
    let mut streams =
        Streams::with_output(route.audio(), cut_selection, observer.output_channels())?;
    observer.tracks(audio_tracks(route, set, options.audio))?;
    streams.output.hash = hash;
    if hash {
        streams.video.enable_picture_budget();
    }
    let cells = (route.first_cell()..=route.last_cell())
        .map(|n| route.cell(n).map_err(invalid))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    // Linear playback does not select a subpicture stream. Caption history is
    // the remaining state that can require a complete route scan.
    let time_map = (route.first_cell() == 1)
        .then(|| set.time_map(route.pgc_number()).ok().flatten())
        .flatten();
    let anchor = cache.prepare_with_map(
        &mut udf,
        &files,
        &cells,
        !set.has_declared_captions() || cache.allows_caption_restart(),
        time_map,
        None,
        observer,
    )?;
    observer.startup_stage("seek cache ready");
    let mut input = vec![0; 32 * 2048];
    let mut ps_digest = Sha256::new();
    let mut sectors = 0_u64;
    for n in route.first_cell()..=route.last_cell() {
        let cell = route.cell(n).map_err(invalid)?;
        if anchor.is_some_and(|a| cell.last_sector.0 < a) {
            continue;
        }
        let mut chapter_number = options.chapter;
        for chapter in options.chapter..=options.end_chapter.unwrap_or(title.chapters) {
            let entry = set
                .chapter(u16::from(title.title_in_set), chapter)
                .map_err(invalid)?;
            if set
                .pgc(entry.pgc)
                .map_err(invalid)?
                .program_cell(entry.program)
                .map_err(invalid)?
                <= n
            {
                chapter_number = chapter;
            }
        }
        streams
            .output
            .chapter_boundary(streams.video_bytes, chapter_number);
        let mut sector = u64::from(cell.first_sector.0.max(anchor.unwrap_or(0)));
        let end = u64::from(cell.last_sector.0) + 1;
        eprintln!("cell={n} first_sector={sector} last_sector={}", end - 1);
        while sector < end {
            observer.poll()?;
            let requested = (end - sector).min(32);
            let (file, offset, count) = locate(&files, sector, requested)?;
            let bytes = usize::try_from(count)? * 2048;
            udf.read_file_blocks(files[file], offset, &mut input[..bytes])
                .map_err(invalid)?;
            if hash {
                ps_digest.update(&input[..bytes]);
            }
            streams.push_dvd_blocks(&mut parser, &input[..bytes], observer)?;
            sector += u64::from(count);
            sectors += u64::from(count);
        }
        // A cell must not cut a PS packet. Keep A/V and timestamp state across cells.
        parser.finish().map_err(invalid)?;
    }
    streams.finish_to(observer)?;
    if hash {
        println!("sectors={sectors} ps_sha256={}", hash_hex(ps_digest));
        streams.print();
    }
    println!("elapsed_seconds={:.6}", started.elapsed().as_secs_f64());
    Ok(())
}

/// Decodes one navigation route. Cell addresses use the selected domain's VOB set.
#[cfg(test)]
pub(crate) fn decode_route(
    path: &std::path::Path,
    route: &crate::dvd_navigation::Route,
    observer: &mut dyn Observer,
) -> Result<()> {
    decode_route_cached(
        path,
        route,
        observer,
        &mut crate::dvd_seek::Cache::default(),
    )
}
#[cfg(test)]
pub(crate) fn decode_route_cached(
    path: &std::path::Path,
    route: &crate::dvd_navigation::Route,
    observer: &mut dyn Observer,
    cache: &mut crate::dvd_seek::Cache,
) -> Result<()> {
    decode_route_cached_source(
        &DriveSpec::Image(path.to_path_buf()),
        route,
        observer,
        cache,
    )
}

#[cfg(test)]
pub(crate) fn decode_route_cached_source(
    source: &DriveSpec,
    route: &crate::dvd_navigation::Route,
    observer: &mut dyn Observer,
    cache: &mut crate::dvd_seek::Cache,
) -> Result<()> {
    observer.poll()?;
    let device = DvdBlockDevice::open(source)?;
    observer.startup_stage("drive open");
    let mut udf = UdfReader::mount(device).map_err(invalid)?;
    observer.startup_stage("source mounted");
    cache.metadata = crate::dvd_metadata::Shared::default();
    decode_route_cached_udf(&mut udf, route, observer, cache)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn decode_route_cached_udf(
    udf: &mut UdfReader<DvdBlockDevice>,
    route: &crate::dvd_navigation::Route,
    observer: &mut dyn Observer,
    cache: &mut crate::dvd_seek::Cache,
) -> Result<()> {
    use crate::dvd_navigation::Domain;
    observer.poll()?;
    let (files, title_ifo) = {
        let mut metadata = cache
            .metadata
            .lock()
            .map_err(|_| invalid("metadata lock poisoned"))?;
        let files = metadata.files(udf, route.position.domain)?;
        let ifo = match route.position.domain {
            Domain::Title(n) => Some(metadata.load(udf, n)?),
            _ => None,
        };
        (files, ifo)
    };
    let scope = match route.position.domain {
        Domain::Manager => 0,
        Domain::Menu(n) | Domain::Title(n) => n,
    };
    udf.device_mut().register_css_scope(scope, &files)?;
    observer.startup_stage("VOB files located");
    let total: u64 = files.iter().map(|f| f.information_length / 2048).sum();
    cache.angles.bind(
        udf.device_mut().media_generation()?,
        files
            .iter()
            .map(|file| (u64::from(file.first_lba.0), file.information_length)),
    );
    let mut cells = route.cells.as_slice();
    let (first, segment) = if let Some(tick) = observer.seek_target() {
        clock::seek_segment(cells, tick, |cell, sector| {
            observer.poll()?;
            let (file, offset, _) = locate(&files, u64::from(sector), 1)?;
            let mut bytes = [0; 2048];
            udf.read_file_blocks(files[file], offset, &mut bytes)
                .map_err(invalid)?;
            let nav = dvd_p4_dvd_menu::nav::Nav::sector(&bytes)
                .map_err(invalid)?
                .ok_or_else(|| invalid("clock boundary has no NAV"))?;
            if nav.sector != sector
                || nav.end_sector > cell.last_sector.0
                || nav.vob != cell.vob_id
                || nav.cell != cell.cell_id
                || nav.end <= nav.start
            {
                return Err(invalid("clock boundary NAV/IFO mismatch"));
            }
            Ok((nav.start, nav.end))
        })?
    } else {
        (0, None)
    };
    cells = &cells[first..];
    let mut streams = Streams::with_output(route.audio, true, observer.output_channels())?;
    streams.allow_silent = true;
    if let Some(segment) = segment {
        streams.output.pts_offset = segment.offset;
        observer.clock_segment(segment)?;
    }
    streams.output.hash = false;
    streams.output.chapter_boundary(0, route.position.chapter);
    let mut storage = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut storage);
    let title_set = title_ifo
        .as_deref()
        .map(TitleSet::parse)
        .transpose()
        .map_err(invalid)?;
    let allow_local =
        title_set.is_some_and(|set| !set.has_declared_captions() || cache.allows_caption_restart());
    let time_map = title_set.and_then(|set| {
        (route.position.first_cell == 1 && first == 0)
            .then(|| set.time_map(route.position.pgc).ok().flatten())
            .flatten()
    });
    // Native seek indexes cannot compare PTS across declared resets. Index only
    // this clock segment; subsequent segments remain in the sequential route.
    let clock_end = cells
        .iter()
        .skip(1)
        .position(|c| c.category & 0x0200 != 0)
        .map_or(cells.len(), |n| n + 1);
    let anchor = cache.prepare_with_map(
        udf,
        &files,
        &cells[..clock_end],
        allow_local,
        time_map,
        route.subpicture,
        &mut clock::NativeSeek {
            output: observer,
            offset: streams.output.pts_offset,
        },
    )?;
    observer.startup_stage("seek cache ready");
    let mut input = vec![0; 32 * 2048];
    let mut cursor = dvd_p4_playback::angle::Cursor::new(cells, total)?;
    if let Some(anchor) = anchor {
        cursor.start_at(anchor)?;
    }
    let mut first_span = true;
    let mut single_reference_end = None;
    let mut nav_end = None;
    while let Some(cell) = cursor.next(&mut cache.angles, |sector, bytes| {
        observer.poll()?;
        let (file, offset, _) = locate(&files, u64::from(sector), 1)?;
        udf.read_file_blocks(files[file], offset, bytes)
            .map_err(invalid)
    })? {
        if first_span {
            observer.startup_stage("first sector span ready");
            first_span = false;
        }
        if anchor.is_some_and(|a| cell.last_sector.0 < a) {
            continue;
        }
        if !vob_route::valid_cells(&[cell], total) {
            return Err("navigation cell exceeds VOB set".into());
        }
        let mut sector = u64::from(cell.first_sector.0.max(anchor.unwrap_or(0)));
        if let Some((_, chapter)) = route
            .chapter_sectors
            .iter()
            .filter(|&&(at, _)| u64::from(at) <= sector)
            .max_by_key(|&&(at, _)| at)
        {
            streams
                .output
                .chapter_boundary(streams.video_bytes, *chapter);
        }
        let end = u64::from(cell.last_sector.0) + 1;
        while sector < end {
            observer.poll()?;
            let (file, offset, count) = locate(&files, sector, (end - sector).min(32))?;
            let bytes = count as usize * 2048;
            udf.read_file_blocks(files[file], offset, &mut input[..bytes])
                .map_err(invalid)?;
            for (n, block) in input[..bytes].as_chunks::<2048>().0.iter().enumerate() {
                if let Some(mut nav) =
                    dvd_p4_dvd_menu::nav::Nav::sector(block).map_err(|error| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "invalid DVD NAV in {:?} at sector {}: {error:?}",
                                route.position.domain,
                                sector + n as u64
                            ),
                        )
                    })?
                {
                    if u64::from(nav.sector) != sector + n as u64
                        || nav.end_sector > cell.last_sector.0
                        || nav.vob != cell.vob_id
                        || nav.cell != cell.cell_id
                    {
                        return Err("NAV/IFO cell address mismatch".into());
                    }
                    if cells.iter().skip(1).any(|original| {
                        u64::from(original.first_sector.0) == sector + n as u64
                            && original.category & 0x0200 != 0
                    }) && streams.video_bytes != 0
                    {
                        parser.finish().map_err(invalid)?;
                        streams.begin_clock_segment(
                            nav.start,
                            nav_end.ok_or("clock reset without previous NAV end")?,
                            nav.sector,
                            observer,
                        )?;
                        parser.reset();
                    }
                    nav_end = Some(nav.end);
                    single_reference_end =
                        if matches!(route.position.domain, Domain::Manager | Domain::Menu(_)) {
                            nav.single_reference_end
                        } else {
                            None
                        };
                    // NAV uses 32-bit clocks. Keep sentinel highlight ends intact.
                    let offset = streams.output.pts_offset;
                    let shifted = |value: u32| {
                        u32::try_from(shift_pts(u64::from(value), offset)).map_err(invalid)
                    };
                    nav.start = shifted(nav.start)?;
                    nav.end = shifted(nav.end)?;
                    if nav.highlights.status != 0 {
                        nav.highlights.start = shifted(nav.highlights.start)?;
                        if nav.highlights.end != u32::MAX {
                            nav.highlights.end = shifted(nav.highlights.end)?;
                        }
                        if nav.highlights.selection_end != u32::MAX {
                            nav.highlights.selection_end = shifted(nav.highlights.selection_end)?;
                        }
                    }
                    observer.nav(nav)?;
                }
                streams.push_dvd_blocks(&mut parser, block, observer)?;
                if single_reference_end.is_some_and(|last| u64::from(last) == sector + n as u64) {
                    streams
                        .video
                        .release_intra_picture(|event| streams.output.event(event, observer))?;
                    single_reference_end = None;
                }
            }
            sector += u64::from(count);
        }
        parser.finish().map_err(invalid)?;
    }
    streams.finish_to(observer)
}

/// Limits each read to one physical file, one selected cell, and the input buffer.
pub(crate) fn locate(
    files: &[UdfFile],
    sector: u64,
    requested: u64,
) -> io::Result<(usize, u32, u32)> {
    let read = dvd_p4_dvd_ifo::locate_vob(
        files.iter().map(|file| file.information_length / 2048),
        sector,
        requested,
    )
    .ok_or_else(|| invalid("empty read or sector outside VOB set"))?;
    Ok((read.file, read.block, read.blocks))
}

fn invalid(error: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{error:?}"))
}

#[derive(Default)]
struct HashWriter(Sha256);
impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct VideoOutput {
    captions: crate::dvd_captions::Extractor,
    digest: HashWriter,
    timestamps: VideoPtsAssociator<256>,
    timeline: VideoTimeline,
    pts_offset: u64,
    first_pts: Option<u64>,
    end_pts: Option<u64>,
    hash: bool,
    chapters: VecDeque<(u64, u16)>,
}
impl VideoOutput {
    fn chapter_boundary(&mut self, offset: u64, chapter: u16) {
        if self.chapters.back().is_none_or(|entry| entry.1 != chapter) {
            self.chapters.push_back((offset, chapter));
        }
    }

    fn event(&mut self, event: HostVideoEvent, observer: &mut dyn Observer) -> io::Result<()> {
        if let VideoEvent::FormatChanged(format) = event {
            observer.format(format)?;
        }
        if let VideoEvent::Frame(frame) = event {
            let raw = self
                .timestamps
                .take(frame.syntax.first_picture().source_range.start);
            let duration = frame.presentation.duration;
            let mut pts = self
                .timeline
                .resolve(raw, duration.numerator, duration.denominator)
                .map_err(invalid)?;
            pts.pts_90khz = shift_pts(pts.pts_90khz, self.pts_offset);
            self.first_pts.get_or_insert(pts.pts_90khz);
            self.end_pts = Some(pts.pts_90khz + u64::from(pts.duration_90khz));
            if self.hash {
                write_visible_frame(&mut self.digest, frame.layout, frame.frame.as_ref())?;
            }
            let source = frame.syntax.first_picture().source_range.start;
            while self.chapters.len() > 1 && self.chapters[1].0 <= source {
                self.chapters.pop_front();
            }
            let chapter = self.chapters.front().map_or(0, |entry| entry.1);
            match self.captions.picture(
                frame.syntax.first_picture().header.position.byte_offset,
                frame.syntax.first_picture().header.temporal_reference,
                frame.presentation,
            ) {
                Ok(fields) => observer.captions(fields),
                Err(error) => {
                    eprintln!("DVD captions disabled for this route: {error}");
                    observer.reset_captions();
                }
            }
            observer.video(frame, pts, chapter)?;
        }
        Ok(())
    }
}

struct Streams {
    video: IncrementalVideoDecoder,
    output: VideoOutput,
    audio: Option<Audio>,
    allow_silent: bool,
    selected_audio_packets: u64,
    cut_selection: bool,
    discarded_audio_bytes: usize,
    audio_digest: Sha256,
    sample_frames: u64,
    first_audio_tick: Option<u64>,
    end_audio_tick: Option<u64>,
    header_disagreements: u64,
    video_bytes: u64,
    selected_video_stream: Option<u8>,
    seek_sequence_header: bool,
}
impl Streams {
    #[cfg(test)]
    fn new() -> Result<Self> {
        Self::with_audio(
            AudioStream {
                codec: dvd_p4_dvd_ifo::AudioCodec::Lpcm,
                stream_number: 0,
                channels: 2,
                lpcm: None,
            },
            false,
        )
    }
    #[cfg(test)]
    fn with_audio(selected: AudioStream, cut_selection: bool) -> Result<Self> {
        Self::with_output(Some(selected), cut_selection, 2)
    }
    fn with_output(
        selected: Option<AudioStream>,
        cut_selection: bool,
        output_channels: u8,
    ) -> Result<Self> {
        Ok(Self {
            video: IncrementalVideoDecoder::default(),
            output: VideoOutput {
                hash: true,
                ..VideoOutput::default()
            },
            audio: selected
                .map(|stream| Audio::with_channels(stream, output_channels))
                .transpose()?,
            cut_selection,
            allow_silent: false,
            selected_audio_packets: 0,
            discarded_audio_bytes: 0,
            audio_digest: Sha256::new(),
            sample_frames: 0,
            first_audio_tick: None,
            end_audio_tick: None,
            header_disagreements: 0,
            video_bytes: 0,
            selected_video_stream: None,
            seek_sequence_header: false,
        })
    }

    fn begin_clock_segment(
        &mut self,
        start: u32,
        previous_end: u32,
        sector: u32,
        observer: &mut dyn Observer,
    ) -> Result<()> {
        self.video
            .finish(|event| self.output.event(event, observer))?;
        let output_start = shift_pts(u64::from(previous_end), self.output.pts_offset);
        let offset = output_start.wrapping_sub(u64::from(start)) & PTS_MASK;
        if let Some(audio) = &mut self.audio {
            audio.begin_clock_segment()?;
        }
        self.video.restart_segment();
        self.seek_sequence_header = true;
        self.output.timestamps = VideoPtsAssociator::new();
        self.output.timeline = VideoTimeline::new();
        self.output.captions = crate::dvd_captions::Extractor::default();
        let chapter = self.output.chapters.back().map_or(0, |entry| entry.1);
        self.output.chapters.clear();
        self.output.chapter_boundary(0, chapter);
        self.output.pts_offset = offset;
        self.video_bytes = 0;
        observer.clock_segment(ClockSegment {
            output_start,
            offset,
            sector,
        })?;
        Ok(())
    }

    #[cfg(test)]
    fn push(&mut self, parser: &mut ProgramStreamParser<'_>, bytes: &[u8]) -> Result<()> {
        self.push_to(parser, bytes, &mut ())
    }

    // DVDInfo PCI_GI 0x0c supplies the first presentation time when leading
    // pictures have no PES PTS. Read NAV in stream order, before video starts.
    fn push_dvd_blocks(
        &mut self,
        parser: &mut ProgramStreamParser<'_>,
        bytes: &[u8],
        observer: &mut dyn Observer,
    ) -> Result<()> {
        if self.video_bytes != 0 {
            return self.push_to(parser, bytes, observer);
        }
        for block in bytes.chunks(2048) {
            if self.video_bytes == 0
                && block.len() == 2048
                && let Some(nav) = dvd_p4_dvd_menu::nav::Nav::sector(block).map_err(invalid)?
            {
                self.output.timeline =
                    VideoTimeline::with_initial_pts(u64::from(nav.start)).map_err(invalid)?;
            }
            self.push_to(parser, block, observer)?;
        }
        Ok(())
    }

    fn push_video(
        &mut self,
        mut payload: &[u8],
        pts: Option<u64>,
        observer: &mut dyn Observer,
    ) -> Result<()> {
        if self.seek_sequence_header {
            let Some(at) = payload.windows(4).position(|b| b == [0, 0, 1, 0xb3]) else {
                return Ok(());
            };
            payload = &payload[at..];
            self.seek_sequence_header = false;
        }
        self.output
            .timestamps
            .push_packet(pts, payload)
            .map_err(invalid)?;
        if let Err(error) = self.output.captions.push(payload) {
            eprintln!("DVD captions disabled for this route: {error}");
            observer.reset_captions();
        }
        self.video
            .push(payload, |event| self.output.event(event, observer))?;
        self.video_bytes += u64::try_from(payload.len())?;
        Ok(())
    }

    fn push_to(
        &mut self,
        parser: &mut ProgramStreamParser<'_>,
        bytes: &[u8],
        observer: &mut dyn Observer,
    ) -> Result<()> {
        let mut offset = 0;
        while offset < bytes.len() {
            observer.poll()?;
            let progress = parser.push(&bytes[offset..]);
            offset += progress.consumed;
            match progress.status {
                Status::NeedInput => break,
                Status::Error(error) => return Err(invalid(error).into()),
                Status::Event(Event::Video {
                    stream_id,
                    pts_90khz,
                    payload,
                    ..
                }) => {
                    if stream_id != *self.selected_video_stream.get_or_insert(stream_id) {
                        continue;
                    }
                    self.push_video(payload, pts_90khz, observer)?;
                }
                Status::Event(Event::PrivateStream1 {
                    pts_90khz, payload, ..
                }) => {
                    let pts_90khz = pts_90khz.map(|pts| shift_pts(pts, self.output.pts_offset));
                    if dvd_p4_playback::demux::private_stream_1_kind(payload)
                        == dvd_p4_playback::demux::PrivateStream1Kind::Subpicture
                    {
                        observer.subpicture(pts_90khz, payload)?;
                        continue;
                    }
                    if let Some(audio) = &mut self.audio {
                        if audio.stream().codec != dvd_p4_dvd_ifo::AudioCodec::Mp2
                            && payload.first() == Some(&audio.stream().substream_id())
                        {
                            self.selected_audio_packets += 1;
                        }
                        let sample_rate_hz = audio.sample_rate_hz();
                        self.header_disagreements +=
                            audio.push(payload, pts_90khz, |output, samples| {
                                let time = output.first_tick_720khz;
                                self.first_audio_tick.get_or_insert(time);
                                self.end_audio_tick = Some(
                                    time + u64::try_from(output.sample_frames).map_err(invalid)?
                                        * 720_000
                                        / u64::from(sample_rate_hz),
                                );
                                if self.output.hash {
                                    self.audio_digest.update(samples);
                                }
                                observer.audio(output, samples)?;
                                self.sample_frames +=
                                    u64::try_from(output.sample_frames).map_err(invalid)?;
                                Ok(())
                            })?;
                    }
                }
                Status::Event(Event::Audio {
                    stream_id,
                    pts_90khz,
                    payload,
                }) => {
                    if let Some(audio) = &mut self.audio {
                        if audio.stream().codec == dvd_p4_dvd_ifo::AudioCodec::Mp2
                            && stream_id == audio.stream().substream_id()
                        {
                            self.selected_audio_packets += 1;
                        }
                        audio.push_mpeg(stream_id, payload, pts_90khz, |output, samples| {
                            let time = output.first_tick_720khz;
                            self.first_audio_tick.get_or_insert(time);
                            self.end_audio_tick = Some(
                                time + u64::try_from(output.sample_frames).map_err(invalid)? * 15,
                            );
                            if self.output.hash {
                                self.audio_digest.update(samples);
                            }
                            observer.audio(output, samples)?;
                            self.sample_frames +=
                                u64::try_from(output.sample_frames).map_err(invalid)?;
                            Ok(())
                        })?;
                    }
                }
                Status::Event(Event::Pack { .. } | Event::Skipped { .. } | Event::End) => {}
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn finish(&mut self) -> Result<()> {
        self.finish_to(&mut ())
    }

    fn finish_to(&mut self, observer: &mut dyn Observer) -> Result<()> {
        if let Some(audio) = &self.audio {
            self.discarded_audio_bytes = audio.finish(self.cut_selection)?;
        }
        // Signal audio EOF before flushing delayed video pictures. This signal
        // does not classify an empty audio queue as EOF during forward decoding.
        observer.audio_finished()?;
        self.video
            .finish(|event| self.output.event(event, observer))?;
        self.video.finish_picture_budget();
        if self.video.report().frames == 0
            || (self.audio.is_some()
                && self.sample_frames == 0
                && observer.seek_target().is_none()
                && !(self.allow_silent && self.selected_audio_packets == 0))
        {
            return Err(
                "selected range contains no decoded video or selected audio samples".into(),
            );
        }
        Ok(())
    }

    fn print(self) {
        println!(
            "video_frames={} video_bytes={} video_sha256={}",
            self.video.report().frames,
            self.video_bytes,
            hash_hex(self.output.digest.0)
        );
        println!(
            "video_first_pts_90khz={:?} video_end_pts_90khz={:?}",
            self.output.first_pts, self.output.end_pts
        );
        println!("discarded_audio_tail_bytes={}", self.discarded_audio_bytes);
        println!(
            "audio_sample_frames={} audio_sha256={} header_disagreements={}",
            self.sample_frames,
            hash_hex(self.audio_digest),
            self.header_disagreements
        );
        println!(
            "audio_first_tick_720khz={:?} audio_end_tick_720khz={:?}",
            self.first_audio_tick, self.end_audio_tick
        );
    }
}

fn hash_hex(hash: Sha256) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(text, "{byte:02x}").expect("String writes cannot fail");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{Options, arguments, locate};
    use dvd_p4_udf::{DiscLba, UdfFile};

    fn options(args: &[&str]) -> super::Result<Options> {
        arguments(&mut args.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn selection_arguments_are_one_based_and_unambiguous() {
        let default = options(&["disc.iso"]).unwrap();
        assert_eq!(
            (default.title, default.chapter, default.end_chapter),
            (1, 1, None)
        );
        let selected = options(&[
            "disc.iso",
            "--chapter",
            "9",
            "--title",
            "2",
            "--end-chapter",
            "10",
        ])
        .unwrap();
        assert_eq!(
            (selected.title, selected.chapter, selected.end_chapter),
            (2, 9, Some(10))
        );
        for args in [
            vec![],
            vec!["disc.iso", "--chapter"],
            vec!["disc.iso", "--title", "0"],
            vec!["disc.iso", "--chapter", "-1"],
            vec!["disc.iso", "--title", "65536"],
            vec!["disc.iso", "--title", "1", "--title", "2"],
            vec!["disc.iso", "--wat", "1"],
            vec!["disc.iso", "--chapter", "9", "--end-chapter", "8"],
        ] {
            assert!(options(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn first_play_excludes_direct_selection() {
        assert!(!options(&["disc.iso"]).unwrap().first_play);
        assert!(options(&["disc.iso", "--first-play"]).unwrap().first_play);
        for args in [
            vec!["disc.iso", "--first-play", "--first-play"],
            vec!["disc.iso", "--first-play", "--title", "1"],
            vec!["disc.iso", "--first-play", "--chapter", "1"],
            vec!["disc.iso", "--first-play", "--end-chapter", "2"],
        ] {
            assert!(options(&args).is_err(), "{args:?}");
        }
        assert_eq!(
            options(&["disc.iso", "--first-play", "--audio", "2"])
                .unwrap()
                .audio,
            2
        );
    }

    #[test]
    fn speaker_output_options_are_explicit_and_mutually_exclusive() {
        use dvd_p4_host::audio::{OutputPreference, SurroundMap};
        assert_eq!(
            options(&["disc.iso"]).unwrap().output,
            OutputPreference::Auto
        );
        assert_eq!(
            options(&["disc.iso", "--stereo"]).unwrap().output,
            OutputPreference::Stereo
        );
        assert_eq!(
            options(&["disc.iso", "--speaker-map", "FL,FR,FC,LFE,SL,SR"])
                .unwrap()
                .output,
            OutputPreference::Surround(SurroundMap::STANDARD)
        );
        for args in [
            vec!["disc.iso", "--speaker-map"],
            vec![
                "disc.iso",
                "--stereo",
                "--speaker-map",
                "FL,FR,FC,LFE,SL,SR",
            ],
            vec!["disc.iso", "--speaker-map", "FL,FR"],
            vec!["disc.iso", "--stereo", "--stereo"],
        ] {
            assert!(options(&args).is_err());
        }
    }

    #[test]
    fn reads_stop_at_file_cell_and_buffer_boundaries() {
        let files = [
            UdfFile {
                first_lba: DiscLba(100),
                information_length: 3 * 2048,
                extent_length: 3 * 2048,
                file_type: 5,
            },
            UdfFile {
                first_lba: DiscLba(900),
                information_length: 5 * 2048,
                extent_length: 5 * 2048,
                file_type: 5,
            },
        ];
        assert_eq!(locate(&files, 2, 4).unwrap(), (0, 2, 1));
        assert_eq!(locate(&files, 3, 4).unwrap(), (1, 0, 4));
        assert_eq!(locate(&files, 3, 1).unwrap(), (1, 0, 1));
        assert_eq!(locate(&files, 7, 32).unwrap(), (1, 4, 1));
        assert!(locate(&files, 8, 1).is_err());
        assert!(locate(&files, u64::MAX, 1).is_err());
        assert!(locate(&files, 0, 0).is_err());
        // A cell spanning both VOB files must produce exactly these physical LBAs.
        let mut sector = 1;
        let mut physical = Vec::new();
        while sector < 6 {
            let (file, offset, count) = locate(&files, sector, 6 - sector).unwrap();
            physical.extend((0..count).map(|n| files[file].first_lba.0 + offset + n));
            sector += u64::from(count);
        }
        assert_eq!(physical, [101, 102, 900, 901, 902]);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::{Observer, Streams, hash_hex};
    use crate::dvd_audio::AudioOutput;
    use dvd_p4_host::{HostDecodedFrame, write_visible_frame};
    use dvd_p4_mpeg_ps::{MAX_UNIT_BYTES, ProgramStreamParser};
    use dvd_p4_mpeg2::VideoFormat;
    use dvd_p4_player_core::VideoTimestamp;
    use sha2::{Digest, Sha256};
    use std::io;

    mod fixture {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/playback_fixture.rs"
        ));
    }
    use fixture::pes;

    fn cell() -> (Vec<u8>, Vec<u8>) {
        (
            fixture::gray_lpcm(fixture::CASES[1]),
            fixture::expected_pcm(fixture::CASES[1]),
        )
    }

    fn startup_frame_pts(batches: impl IntoIterator<Item = Vec<u8>>) -> super::Result<Vec<u64>> {
        #[derive(Default)]
        struct Capture(Vec<u64>);
        impl Observer for Capture {
            fn video(
                &mut self,
                frame: HostDecodedFrame,
                pts: VideoTimestamp,
                _: u16,
            ) -> io::Result<()> {
                assert_eq!(pts.duration_90khz, 3600);
                let mut pixels = Vec::new();
                write_visible_frame(&mut pixels, frame.layout, frame.frame.as_ref())?;
                assert!(pixels.iter().all(|&sample| sample == 128));
                self.0.push(pts.pts_90khz);
                Ok(())
            }
        }
        let mut streams = Streams::with_output(None, false, 2)?;
        let mut storage = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut storage);
        let mut capture = Capture::default();
        for bytes in batches {
            streams.push_dvd_blocks(&mut parser, &bytes, &mut capture)?;
        }
        parser.finish().map_err(super::invalid)?;
        streams.finish_to(&mut capture)?;
        Ok(capture.0)
    }

    #[test]
    fn continuous_clock_segments_drain_reordered_video_and_rebase_spu() {
        #[derive(Default)]
        struct Capture {
            frames: Vec<(u64, u16)>,
            spu: Vec<u64>,
            segments: Vec<super::ClockSegment>,
            formats: Vec<usize>,
            eof: usize,
        }
        impl Observer for Capture {
            fn video(
                &mut self,
                _: HostDecodedFrame,
                pts: VideoTimestamp,
                chapter: u16,
            ) -> io::Result<()> {
                self.frames.push((pts.pts_90khz, chapter));
                Ok(())
            }
            fn format(&mut self, _: VideoFormat) -> io::Result<()> {
                self.formats.push(self.frames.len());
                Ok(())
            }
            fn clock_segment(&mut self, segment: super::ClockSegment) -> io::Result<()> {
                assert_eq!(self.frames.len(), 3);
                self.segments.push(segment);
                Ok(())
            }
            fn subpicture(&mut self, pts: Option<u64>, _: &[u8]) -> io::Result<()> {
                self.spu.push(pts.unwrap());
                Ok(())
            }
            fn audio_finished(&mut self) -> io::Result<()> {
                self.eof += 1;
                Ok(())
            }
        }
        for origin in [90_000_u32, 0xffff_0000] {
            let mut streams = Streams::with_output(None, true, 2).unwrap();
            let mut storage = vec![0; MAX_UNIT_BYTES];
            let mut parser = ProgramStreamParser::new(&mut storage);
            let mut capture = Capture::default();
            streams.output.chapter_boundary(0, 1);
            streams
                .push_dvd_blocks(
                    &mut parser,
                    &fixture::leading_b_startup_stream(origin, None),
                    &mut capture,
                )
                .unwrap();
            parser.finish().unwrap();
            streams.output.chapter_boundary(streams.video_bytes, 2);
            streams
                .begin_clock_segment(7_606, origin + 10_800, 102, &mut capture)
                .unwrap();
            assert_eq!(capture.eof, 0, "input reset must not finish output audio");
            parser.reset();
            streams
                .push_to(
                    &mut parser,
                    &pes(0xe0, 7_606, &[0, 0, 1, 1, 0xff]),
                    &mut capture,
                )
                .unwrap();
            assert_eq!(
                streams.video_bytes, 0,
                "leading partial elementary input must not precede the sequence header"
            );
            streams
                .push_dvd_blocks(
                    &mut parser,
                    &fixture::leading_b_startup_stream(7_606, None),
                    &mut capture,
                )
                .unwrap();
            streams
                .push_to(&mut parser, &pes(0xbd, 7_606, &[0x20, 0, 0]), &mut capture)
                .unwrap();
            parser.finish().unwrap();
            streams.finish_to(&mut capture).unwrap();
            assert_eq!(
                capture.frames,
                (0..6)
                    .map(|n| (u64::from(origin) + n * 3600, if n < 3 { 1 } else { 2 }))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                capture.formats,
                [0, 3],
                "old pictures drain before new format"
            );
            assert_eq!(capture.spu, [u64::from(origin) + 10_800]);
            assert_eq!(
                capture.segments[0].native_tick((u64::from(origin) + 10_800) * 8),
                7_606 * 8
            );
            assert_eq!(capture.eof, 1);
            assert_eq!(streams.video.report().frames, 6);
        }
    }

    #[test]
    fn nav_start_anchors_leading_b_pictures_without_replacing_explicit_pts() {
        for nav_pts in [90_000, 180_000] {
            for first_b_pts in [None, Some(u64::from(nav_pts) + 90)] {
                let ps = fixture::leading_b_startup_stream(nav_pts, first_b_pts);
                for split in [2048, ps.len()] {
                    let frames = startup_frame_pts(ps.chunks(split).map(<[u8]>::to_vec)).unwrap();
                    let first = first_b_pts.unwrap_or(u64::from(nav_pts));
                    assert_eq!(frames, [first, first + 3600, u64::from(nav_pts) + 7200]);
                }
            }
        }
    }

    #[test]
    fn video_stream_selection_matches_p4_and_ignores_other_payloads() {
        for id in [0xe0, 0xe3, 0xef] {
            let ps = fixture::selected_video_startup_stream(id);
            assert_eq!(startup_frame_pts([ps]).unwrap(), [90_000, 93_600, 97_200]);
        }
    }

    #[test]
    fn nav_hint_is_not_reused_by_a_new_route() {
        let ps = fixture::leading_b_startup_stream(90_000, None);
        assert_eq!(startup_frame_pts([ps.clone()]).unwrap()[0], 90_000);
        assert!(
            startup_frame_pts([ps[2048..].to_vec()])
                .unwrap_err()
                .to_string()
                .contains("MissingVideoAnchor")
        );
    }

    #[test]
    fn still_picture_is_emitted_before_trailing_audio_and_route_eof() {
        let (bytes, _) = cell();
        let video_end = 6 + usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        // Remove the sequence-end code from the independently generated I-frame.
        let mut video = bytes[14..video_end].to_vec();
        assert_eq!(&video[video.len() - 4..], &[0, 0, 1, 0xb7]);
        video.truncate(video.len() - 4);
        let mut streams = Streams::new().unwrap();
        let mut storage = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut storage);
        streams
            .push(&mut parser, &pes(0xe0, 90_000, &video))
            .unwrap();
        assert_eq!(streams.video.report().frames, 0);
        assert!(
            streams
                .video
                .release_intra_picture(|event| streams.output.event(event, &mut ()))
                .unwrap()
        );
        assert_eq!(streams.video.report().frames, 1);
        assert_eq!(streams.sample_frames, 0);
        for index in 0..100 {
            streams
                .push(
                    &mut parser,
                    &pes(0xbd, 90_000 + index * 150, &bytes[video_end + 14..]),
                )
                .unwrap();
        }
        assert!(streams.sample_frames > 0);
        parser.finish().unwrap();
        streams.finish().unwrap();
        assert_eq!(streams.video.report().frames, 1);
    }

    #[test]
    fn navigation_video_only_cell_completes_but_selected_partial_audio_fails() {
        let bytes = cell().0;
        let video_end = 6 + usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        let mut video_only = super::Streams::new().unwrap();
        video_only.allow_silent = true;
        let mut scratch = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        video_only.push(&mut parser, &bytes[..video_end]).unwrap();
        parser.finish().unwrap();
        video_only.finish().unwrap();
        assert_eq!(video_only.video.report().frames, 1);
        assert_eq!(video_only.sample_frames, 0);
        let mut partial = super::Streams::new().unwrap();
        partial.allow_silent = true;
        let mut parser = ProgramStreamParser::new(&mut scratch);
        partial.push(&mut parser, &bytes[..video_end]).unwrap();
        // A selected LPCM header with no complete audio access unit is an error.
        let packet = pes(0xbd, 90_000, &[0xa0, 1, 0, 4, 0, 1, 0x80, 0x12]);
        let result = partial.push(&mut parser, &packet);
        assert!(result.is_err() || partial.finish().is_err());
    }

    #[test]
    fn bytewise_demux_reaches_exact_video_and_audio_hashes() {
        let (bytes, pcm) = cell();
        let mut scratch = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        let mut streams = Streams::new().unwrap();
        for byte in bytes.chunks(1) {
            streams.push(&mut parser, byte).unwrap();
        }
        parser.finish().unwrap();
        streams.finish().unwrap();
        assert_eq!(streams.video.report().frames, 1);
        assert_eq!(streams.sample_frames, 80);
        assert_eq!(streams.output.first_pts, Some(90_000));
        assert_eq!(streams.first_audio_tick, Some(720_000));
        assert_eq!(streams.end_audio_tick, Some(721_200));
        assert_eq!(
            hash_hex(streams.audio_digest),
            hash_hex(Sha256::new_with_prefix(&pcm))
        );
        assert_eq!(
            hash_hex(streams.output.digest.0),
            hash_hex(Sha256::new_with_prefix([128; 384]))
        );
    }

    #[test]
    fn selected_mp2_pes_reaches_host_audio_output() {
        use dvd_p4_dvd_ifo::{AudioCodec, AudioStream};
        let mut bytes = cell().0;
        let mp2 = include_bytes!("../../../testdata/mp2/stereo48.mp2");
        let frame_len = dvd_p4_mp2::FrameHeader::parse(mp2).unwrap().frame_len;
        bytes.extend(pes(0xc3, 90_000, &mp2[..frame_len]));
        bytes.extend(pes(0xc3, 92_160, &mp2[frame_len..frame_len * 2]));
        let mut scratch = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        let mut streams = Streams::with_audio(
            AudioStream {
                codec: AudioCodec::Mp2,
                stream_number: 3,
                channels: 2,
                lpcm: None,
            },
            false,
        )
        .unwrap();
        streams.push(&mut parser, &bytes).unwrap();
        parser.finish().unwrap();
        streams.finish().unwrap();
        assert_eq!(streams.sample_frames, 2 * 1152);
        assert_eq!(streams.first_audio_tick, Some(720_000));
        assert_eq!(streams.end_audio_tick, Some(754_560));
    }

    #[test]
    fn presentation_observer_receives_decoded_media_and_chapter() {
        #[derive(Default)]
        struct Capture {
            formats: usize,
            pictures: Vec<(VideoTimestamp, u16, Vec<u8>)>,
            pcm: Vec<u8>,
        }
        impl Observer for Capture {
            fn format(&mut self, _: VideoFormat) -> io::Result<()> {
                self.formats += 1;
                Ok(())
            }
            fn video(
                &mut self,
                frame: HostDecodedFrame,
                pts: VideoTimestamp,
                chapter: u16,
            ) -> io::Result<()> {
                let mut pixels = Vec::new();
                write_visible_frame(&mut pixels, frame.layout, frame.frame.as_ref())?;
                self.pictures.push((pts, chapter, pixels));
                Ok(())
            }
            fn audio(&mut self, _: AudioOutput, samples: &[u8]) -> io::Result<()> {
                self.pcm.extend_from_slice(samples);
                Ok(())
            }
        }
        for case in fixture::CASES {
            let bytes = fixture::gray_lpcm(case);
            let pcm = fixture::expected_pcm(case);
            let mut storage = vec![0; MAX_UNIT_BYTES];
            let mut parser = ProgramStreamParser::new(&mut storage);
            let mut streams = Streams::new().unwrap();
            streams.output.hash = false;
            streams.output.chapter_boundary(0, 9);
            let mut capture = Capture::default();
            for part in bytes.chunks(13) {
                streams.push_to(&mut parser, part, &mut capture).unwrap();
            }
            parser.finish().unwrap();
            streams.finish_to(&mut capture).unwrap();
            assert_eq!(capture.formats, 1);
            assert_eq!(capture.pcm, pcm);
            assert_eq!(capture.pictures.len(), 1);
            assert_eq!(capture.pictures[0].0.pts_90khz, u64::from(case.pts));
            assert_eq!(capture.pictures[0].1, 9);
            assert_eq!(capture.pictures[0].2, vec![128; 16 * 16 * 3 / 2]);
        }
    }

    #[test]
    fn unsupported_caption_timing_keeps_audio_and_video() {
        #[derive(Default)]
        struct Capture {
            resets: usize,
            pictures: usize,
            pcm: Vec<u8>,
        }
        impl Observer for Capture {
            fn reset_captions(&mut self) {
                self.resets += 1;
            }
            fn video(
                &mut self,
                frame: HostDecodedFrame,
                pts: VideoTimestamp,
                _: u16,
            ) -> io::Result<()> {
                assert_eq!(pts.duration_90khz, 3600);
                let mut pixels = Vec::new();
                write_visible_frame(&mut pixels, frame.layout, frame.frame.as_ref())?;
                assert_eq!(pixels, vec![128; 16 * 16 * 3 / 2]);
                self.pictures += 1;
                Ok(())
            }
            fn audio(&mut self, _: AudioOutput, samples: &[u8]) -> io::Result<()> {
                self.pcm.extend_from_slice(samples);
                Ok(())
            }
        }
        let (plain, expected_pcm) = cell();
        let video_end = 6 + usize::from(u16::from_be_bytes([plain[4], plain[5]]));
        let mut video = plain[14..video_end].to_vec();
        let picture = video.windows(4).position(|b| b == [0, 0, 1, 0]).unwrap();
        // Independent GOP + one DVD caption segment, before the 25 fps picture.
        video.splice(
            picture..picture,
            [
                0, 0, 1, 0xb8, 0, 8, 0, 0x40, 0, 0, 1, 0xb2, 0x43, 0x43, 1, 0xf8, 0x82, 0xff, 0x94,
                0x20, 0xfe, 0x80, 0x80,
            ],
        );
        let mut malformed = video.clone();
        let caption = malformed
            .windows(4)
            .position(|b| b == [0x43, 0x43, 1, 0xf8])
            .unwrap();
        malformed[caption + 3] = 0; // Recognized CC signature, invalid wrapper byte.
        for payload in [video, malformed] {
            let mut bytes = pes(0xe0, 90_000, &payload);
            bytes.extend_from_slice(&plain[video_end..]);
            let mut storage = vec![0; MAX_UNIT_BYTES];
            let mut parser = ProgramStreamParser::new(&mut storage);
            let mut streams = Streams::new().unwrap();
            let mut capture = Capture::default();
            streams.push_to(&mut parser, &bytes, &mut capture).unwrap();
            parser.finish().unwrap();
            streams.finish_to(&mut capture).unwrap();
            assert_eq!(capture.resets, 1);
            assert_eq!(capture.pictures, 1);
            assert_eq!(capture.pcm, expected_pcm);
        }
    }

    #[test]
    fn cell_transition_preserves_partial_pcm_and_timestamp_state() {
        let video: Vec<u8> =
            include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex")
                .split_ascii_whitespace()
                .map(|v| u8::from_str_radix(v, 16).unwrap())
                .collect();
        let source: Vec<u8> = [0x12, 0x34, 0xfe, 0xdc]
            .into_iter()
            .cycle()
            .take(960)
            .collect();
        let mut first_audio = vec![0xa0, 2, 0, 4, 0, 1, 0x80];
        first_audio.extend_from_slice(&source[..321]);
        let mut second_audio = vec![0xa0, 1, 1, 67, 0, 1, 0x80]; // pointer=323: 319 continuation bytes.
        second_audio.extend_from_slice(&source[321..]);
        let mut storage = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut storage);
        let mut streams = Streams::new().unwrap();
        streams
            .push(&mut parser, &pes(0xe0, 90_000, &video))
            .unwrap();
        streams
            .push(&mut parser, &pes(0xbd, 90_000, &first_audio))
            .unwrap();
        parser.finish().unwrap(); // Cell 1 ends; elementary stream decoders stay alive.
        streams
            .push(&mut parser, &pes(0xbd, 90_300, &second_audio))
            .unwrap();
        parser.finish().unwrap();
        streams.finish().unwrap();
        assert_eq!(streams.sample_frames, 240);
        assert_eq!(streams.first_audio_tick, Some(720_000));
        assert_eq!(streams.end_audio_tick, Some(723_600));
        assert_eq!(streams.header_disagreements, 0);
        let expected: Vec<u8> = [0x34, 0x12, 0xdc, 0xfe]
            .into_iter()
            .cycle()
            .take(960)
            .collect();
        assert_eq!(
            hash_hex(streams.audio_digest),
            hash_hex(Sha256::new_with_prefix(expected))
        );
    }

    #[test]
    fn refuses_wrong_audio_and_truncated_packets() {
        let bad = pes(0xbd, 90_000, &[0xa0, 1, 0, 4, 0, 1, 0x80]);
        let mut storage = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut storage);
        assert!(Streams::new().unwrap().push(&mut parser, &bad).is_err());
        let (bytes, _) = cell();
        let mut storage = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut storage);
        let mut streams = Streams::new().unwrap();
        streams
            .push(&mut parser, &bytes[..bytes.len() - 1])
            .unwrap();
        assert!(parser.finish().is_err());
        assert!(streams.finish().is_err()); // No complete LPCM packet was emitted.
    }
}
