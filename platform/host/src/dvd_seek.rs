//! Host I/O adapter for shared seek metadata. Sources and bounds: docs/SEEKING.md.
use crate::{dvd_decode::Observer, dvd_source::DvdBlockDevice};
use dvd_p4_dvd_ifo::{Cell, TimeMap};
#[cfg(test)]
use dvd_p4_host::drive::DriveSpec;
use dvd_p4_playback::seek::{self, Index};
use dvd_p4_udf::{UdfFile, UdfReader};
use std::io;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn invalid(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("seek index {e:?}"))
}
#[derive(Default)]
pub(crate) struct Cache {
    key: Vec<(u64, u64)>,
    index: Option<Index>,
    recent: Option<Recent>,
    #[cfg(test)]
    last_local_sectors: Option<u64>,
}
struct Recent {
    key: Vec<(u64, u64)>,
    lookup: seek::NavLookup,
    rate: Option<u32>,
}
struct LocalStart {
    tick: u64,
    sector: u32,
    entries: usize,
    lookup: seek::NavLookup,
    mode: &'static str,
    sectors_per_second: Option<u32>,
}
struct BufferedRead {
    sector: u32,
    bytes: Vec<u8>,
}
fn read_buffered(chunks: &[BufferedRead], sector: u32, dst: &mut [u8]) -> io::Result<usize> {
    let at = chunks
        .partition_point(|chunk| chunk.sector <= sector)
        .checked_sub(1)
        .and_then(|index| chunks.get(index))
        .ok_or_else(|| invalid("sector absent from forward buffer"))?;
    let offset = usize::try_from(sector - at.sector).map_err(invalid)? * 2048;
    let available = at
        .bytes
        .len()
        .checked_sub(offset)
        .filter(|&bytes| bytes > 0)
        .ok_or_else(|| invalid("sector absent from forward buffer"))?;
    let bytes = available.min(dst.len());
    dst[..bytes].copy_from_slice(&at.bytes[offset..offset + bytes]);
    Ok(bytes)
}
fn read_cached(
    chunks: &mut Vec<BufferedRead>,
    sector: u32,
    dst: &mut [u8],
    mut physical: impl FnMut(u32, &mut [u8]) -> io::Result<usize>,
) -> io::Result<usize> {
    let next = chunks.partition_point(|chunk| chunk.sector <= sector);
    if next > 0 {
        let prior = &chunks[next - 1];
        if u64::from(sector) < u64::from(prior.sector) + (prior.bytes.len() / 2048) as u64 {
            return read_buffered(chunks, sector, dst);
        }
    }
    let limit = chunks.get(next).map_or(dst.len(), |chunk| {
        dst.len().min((chunk.sector - sector) as usize * 2048)
    });
    let bytes = physical(sector, &mut dst[..limit])?;
    if bytes == 0 || bytes > limit || !bytes.is_multiple_of(2048) {
        return Err(invalid("invalid cached sector read"));
    }
    if chunks.iter().map(|chunk| chunk.bytes.len()).sum::<usize>() + bytes > 64 * 1024 * 1024 {
        return Err(invalid("local sector buffer limit"));
    }
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes).map_err(io::Error::other)?;
    copy.extend_from_slice(&dst[..bytes]);
    chunks.try_reserve(1).map_err(io::Error::other)?;
    chunks.insert(
        next,
        BufferedRead {
            sector,
            bytes: copy,
        },
    );
    Ok(bytes)
}
impl Cache {
    #[cfg(test)]
    pub fn prepare(
        &mut self,
        udf: &mut UdfReader<DvdBlockDevice>,
        files: &[UdfFile],
        cells: &[Cell],
        allow_local: bool,
        observer: &mut dyn Observer,
    ) -> Result<Option<u32>> {
        self.prepare_with_map(udf, files, cells, allow_local, None, observer)
    }

    #[allow(clippy::too_many_lines)] // Keep the two seek costs and their common fallback together.
    pub fn prepare_with_map(
        &mut self,
        udf: &mut UdfReader<DvdBlockDevice>,
        files: &[UdfFile],
        cells: &[Cell],
        allow_local: bool,
        time_map: Option<TimeMap<'_>>,
        observer: &mut dyn Observer,
    ) -> Result<Option<u32>> {
        let Some(target) = observer.seek_target() else {
            return Ok(None);
        };
        let key: Vec<_> = files
            .iter()
            .map(|f| (u64::from(f.first_lba.0), f.information_length))
            .chain(
                cells
                    .iter()
                    .map(|c| (u64::from(c.first_sector.0), u64::from(c.last_sector.0))),
            )
            .collect();
        if allow_local && (self.index.is_none() || self.key != key) {
            let sectors_read = std::cell::Cell::new(0_u64);
            let read_failed = std::cell::Cell::new(false);
            let mut read = |sector: u32, dst: &mut [u8]| {
                let (file, offset, count) =
                    crate::dvd_decode::locate(files, u64::from(sector), (dst.len() / 2048) as u64)?;
                let bytes = count as usize * 2048;
                udf.read_file_blocks(files[file], offset, &mut dst[..bytes])
                    .map_err(|error| {
                        read_failed.set(true);
                        invalid(error)
                    })?;
                sectors_read.set(sectors_read.get() + u64::from(count));
                Ok(bytes)
            };
            let local = (|| -> io::Result<Option<LocalStart>> {
                let target_90 =
                    u32::try_from((target / 8).min(u64::from(u32::MAX))).map_err(invalid)?;
                let recent = self.recent.as_ref().and_then(|saved| {
                    let map_rate = time_map.and_then(|map| map.local_sectors_per_second(target_90));
                    let estimated = match (saved.rate, map_rate) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    (saved.key == key
                        && seek::prefer_forward(saved.lookup.before, target_90, estimated))
                    .then_some(saved.lookup)
                });
                let mut buffered = Vec::new();
                let forward = if let Some(previous) = recent {
                    seek::find_nav_forward_bounded(
                        cells,
                        previous.before,
                        target_90,
                        seek::FORWARD_COST_SECTORS,
                        |sector, dst| {
                            let bytes = read(sector, dst)?;
                            let mut copy = Vec::new();
                            copy.try_reserve_exact(bytes).map_err(io::Error::other)?;
                            copy.extend_from_slice(&dst[..bytes]);
                            buffered.try_reserve(1).map_err(io::Error::other)?;
                            buffered.push(BufferedRead {
                                sector,
                                bytes: copy,
                            });
                            Ok(bytes)
                        },
                        || observer.poll(),
                    )?
                    .map(|before| seek::NavLookup { before, ..previous })
                } else {
                    None
                };
                if forward.is_none() {
                    buffered = Vec::new();
                }
                if let Some(at) = forward {
                    let first = u64::from(at.first.start) * 8;
                    let last = u64::from(at.last.end.saturating_sub(9_000).max(at.last.start)) * 8;
                    let tick = target.clamp(first, last);
                    if tick / 8 < u64::from(at.first.start) + 90_000 {
                        return Ok(Some(LocalStart {
                            tick,
                            sector: at.first.sector,
                            entries: 0,
                            lookup: at,
                            mode: "forward",
                            sectors_per_second: None,
                        }));
                    }
                    let earlier = recent.expect("forward lookup has a prior point").before;
                    let window = seek::nav_window(cells, earlier, at.before)?;
                    let index = seek::build(
                        &window,
                        seek::Limits {
                            subtitle_streams: 0,
                            ..seek::Limits::default()
                        },
                        |sector, dst| read_buffered(&buffered, sector, dst),
                        || observer.poll(),
                    )?;
                    return Ok(index.anchor_before(tick).map(|anchor| LocalStart {
                        tick,
                        sector: anchor.sector,
                        entries: index.entry_count(),
                        lookup: at,
                        mode: "forward",
                        sectors_per_second: seek::sectors_per_second(earlier, at.before),
                    }));
                }
                for seconds in [2_u64, 4, 8, 16] {
                    let early =
                        target_90.saturating_sub(u32::try_from(seconds * 90_000).map_err(invalid)?);
                    let hint = time_map.and_then(|map| {
                        let (sector, time) = map.sector_before(early)?;
                        let rate = map.local_sectors_per_second(early)?;
                        (u64::from(target_90.saturating_sub(time)) * u64::from(rate)
                            <= u64::from(seek::FORWARD_COST_SECTORS) * 90_000)
                            .then_some(sector.0)
                    });
                    let mapped = if let Some(sector) = hint {
                        seek::find_nav_from_hint(cells, early, sector, &mut read, || {
                            observer.poll()
                        })?
                    } else {
                        None
                    };
                    let (lookup, mode) = if let Some(lookup) = mapped {
                        (lookup, "time-map")
                    } else {
                        (
                            seek::find_nav(cells, early, &mut read, || observer.poll())?,
                            "binary",
                        )
                    };
                    let first = u64::from(lookup.first.start) * 8;
                    let last =
                        u64::from(lookup.last.end.saturating_sub(9_000).max(lookup.last.start)) * 8;
                    let tick = target.clamp(first, last);
                    if tick / 8 < u64::from(lookup.first.start) + 90_000 {
                        return Ok(Some(LocalStart {
                            tick,
                            sector: lookup.first.sector,
                            entries: 0,
                            lookup,
                            mode,
                            sectors_per_second: None,
                        }));
                    }
                    let Some(before) = seek::find_nav_forward(
                        cells,
                        lookup.before,
                        u32::try_from(tick / 8).map_err(invalid)?,
                        |sector, dst| read_cached(&mut buffered, sector, dst, &mut read),
                        || observer.poll(),
                    )?
                    else {
                        return Ok(None);
                    };
                    let at = seek::NavLookup { before, ..lookup };
                    let window = seek::nav_window(cells, lookup.before, at.before)?;
                    let index = seek::build(
                        &window,
                        seek::Limits {
                            subtitle_streams: 0,
                            ..seek::Limits::default()
                        },
                        |sector, dst| read_cached(&mut buffered, sector, dst, &mut read),
                        || observer.poll(),
                    )?;
                    if let Some(anchor) = index.anchor_before(tick) {
                        return Ok(Some(LocalStart {
                            tick,
                            sector: anchor.sector,
                            entries: index.entry_count(),
                            lookup: at,
                            mode,
                            sectors_per_second: seek::sectors_per_second(lookup.before, at.before),
                        }));
                    }
                    if lookup.before.sector == at.first.sector {
                        break;
                    }
                }
                Ok(None)
            })();
            match local {
                Ok(Some(start)) => {
                    observer.seek_ready(start.tick)?;
                    self.recent = Some(Recent {
                        key: key.clone(),
                        lookup: start.lookup,
                        rate: start.sectors_per_second,
                    });
                    #[cfg(test)]
                    {
                        self.last_local_sectors = Some(sectors_read.get());
                    }
                    if start.entries == 0 {
                        return Ok(None);
                    }
                    eprintln!(
                        "local bounded seek mode={} tick={} sector={} window_entries={} sectors_read={}",
                        start.mode,
                        start.tick,
                        start.sector,
                        start.entries,
                        sectors_read.get(),
                    );
                    return Ok(Some(start.sector));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    return Err(error.into());
                }
                Err(error) if read_failed.get() => return Err(error.into()),
                Err(error) => eprintln!("local bounded seek unavailable: {error}"),
                Ok(None) => eprintln!("local bounded seek has no safe anchor"),
            }
        }
        if self.key != key || self.index.is_none() {
            let index = match seek::build(
                cells,
                seek::Limits::default(),
                |sector, dst| {
                    let (file, offset, count) = crate::dvd_decode::locate(
                        files,
                        u64::from(sector),
                        (dst.len() / 2048) as u64,
                    )?;
                    let bytes = count as usize * 2048;
                    udf.read_file_blocks(files[file], offset, &mut dst[..bytes])
                        .map_err(invalid)?;
                    Ok(bytes)
                },
                || observer.poll(),
            ) {
                Ok(index) => index,
                Err(error) => {
                    if error.kind() == io::ErrorKind::Interrupted {
                        return Err(error.into());
                    }
                    eprintln!("local seek index unavailable; full pre-roll: {error}");
                    return Ok(None);
                }
            };
            self.key = key;
            self.index = Some(index);
        }
        let index = self.index.as_ref().ok_or("seek index absent")?;
        let Some((tick, anchor)) = index.plan(target) else {
            return Ok(None);
        };
        observer.seek_ready(tick)?;
        let Some(anchor) = anchor else {
            return Ok(None);
        };
        for (pts, stream, payload) in index.subtitles_before(anchor.sector) {
            observer.poll()?;
            let mut bytes = Vec::with_capacity(payload.len() + 1);
            bytes.push(stream);
            bytes.extend_from_slice(payload);
            observer.subpicture(Some(pts), &bytes)?;
        }
        eprintln!(
            "local indexed seek tick={tick} sector={} preroll_pts={} entries={}",
            anchor.sector,
            anchor.start,
            index.entry_count()
        );
        Ok(Some(anchor.sector))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::dvd_overlay::Assembly;
    use crate::{
        dvd_audio::AudioOutput,
        dvd_decode,
        dvd_navigation::{Navigator, Route},
        dvd_overlay::Overlays,
    };
    use dvd_p4_dvd_menu::nav::Nav;
    use dvd_p4_host::{HostDecodedFrame, write_visible_frame};
    use dvd_p4_player_core::VideoTimestamp;
    use sha2::{Digest, Sha256};
    struct Target(u64, Option<u64>);
    impl Observer for Target {
        fn seek_target(&self) -> Option<u64> {
            Some(self.0)
        }
        fn seek_ready(&mut self, tick: u64) -> io::Result<()> {
            self.1 = Some(tick);
            Ok(())
        }
    }
    struct StopAfterSeek {
        target: u64,
        ready: Option<u64>,
    }
    impl Observer for StopAfterSeek {
        fn seek_target(&self) -> Option<u64> {
            Some(self.target)
        }
        fn seek_ready(&mut self, tick: u64) -> io::Result<()> {
            self.ready = Some(tick);
            Ok(())
        }
        fn poll(&mut self) -> io::Result<()> {
            if self.ready.is_some() {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        }
    }
    #[test]
    #[ignore = "requires self-authored long ISO: DVDP4_NO_TMAP_ISO"]
    fn long_no_time_map_finds_a_late_anchor() {
        let path = std::path::PathBuf::from(
            std::env::var_os("DVDP4_NO_TMAP_ISO").expect("set DVDP4_NO_TMAP_ISO"),
        );
        let mut nav = Navigator::open(&path).unwrap();
        nav.start().unwrap();
        let route = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap().unwrap();
        assert!(route.subpicture.is_none());
        let mut udf =
            UdfReader::mount(DvdBlockDevice::open(&DriveSpec::Image(path.clone())).unwrap())
                .unwrap();
        let crate::dvd_navigation::Domain::Title(set) = route.position.domain else {
            panic!("fixture must select a title route");
        };
        let ifo = crate::dvd_probe::read_ifo(&mut udf, &format!("VTS_{set:02}_0.IFO")).unwrap();
        assert_eq!(&ifo[0xd4..0xd8], &[0; 4]);
        assert_eq!(
            dvd_p4_dvd_ifo::TitleSet::parse(&ifo)
                .unwrap()
                .chapter_count(1)
                .unwrap(),
            1
        );
        let files = crate::dvd_probe::vob_files(&mut udf, set).unwrap();
        let target = 60 * 60 * 720_000;
        let mut observer = Target(target, None);
        let mut cache = Cache::default();
        let anchor = cache
            .prepare(&mut udf, &files, &route.cells, true, &mut observer)
            .unwrap()
            .unwrap();
        assert!(anchor > route.cells[0].first_sector.0 + 100_000);
        assert_eq!(observer.1, Some(target));
        observer = Target(target + 10 * 720_000, None);
        let next = cache
            .prepare(&mut udf, &files, &route.cells, true, &mut observer)
            .unwrap()
            .unwrap();
        assert!(next > anchor);
        assert_eq!(observer.1, Some(target + 10 * 720_000));
        assert!(cache.last_local_sectors.unwrap() < 7_000);

        // The `play <ISO>` path must use the same bounded seek. Stop before
        // decoding the rest of the long title once the restart is planned.
        let options = dvd_decode::Options {
            source: DriveSpec::Image(path),
            first_play: false,
            title: 1,
            audio: 1,
            output: dvd_p4_host::audio::OutputPreference::Auto,
            chapter: 1,
            end_chapter: None,
        };
        let mut observer = StopAfterSeek {
            target,
            ready: None,
        };
        let mut linear = Cache::default();
        let error =
            dvd_decode::decode_cached(&options, &mut observer, false, &mut linear).unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::Interrupted)
        );
        assert_eq!(observer.ready, Some(target));
        assert!(linear.index.is_none());
        assert!(linear.last_local_sectors.unwrap() < 15_000);
    }
    #[test]
    #[ignore = "requires a local DVD image: DVDP4_LOCAL_SEEK_ISO"]
    fn linear_image_seek_uses_bounded_path() {
        let path = std::path::PathBuf::from(
            std::env::var_os("DVDP4_LOCAL_SEEK_ISO").expect("set DVDP4_LOCAL_SEEK_ISO"),
        );
        let options = dvd_decode::Options {
            source: DriveSpec::Image(path),
            first_play: false,
            title: 1,
            audio: 1,
            output: dvd_p4_host::audio::OutputPreference::Auto,
            chapter: 1,
            end_chapter: None,
        };
        let target = 10_675_624;
        let mut observer = StopAfterSeek {
            target,
            ready: None,
        };
        let mut cache = Cache::default();
        let error =
            dvd_decode::decode_cached(&options, &mut observer, false, &mut cache).unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::Interrupted)
        );
        assert_eq!(observer.ready, Some(target));
        assert!(cache.index.is_none());
        assert!(cache.last_local_sectors.unwrap() < 15_000);

        let mut next = StopAfterSeek {
            target: target + 10 * 720_000,
            ready: None,
        };
        let error = dvd_decode::decode_cached(&options, &mut next, false, &mut cache).unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::Interrupted)
        );
        assert_eq!(next.ready, Some(target + 10 * 720_000));
        assert!(cache.index.is_none());
        assert!(cache.last_local_sectors.unwrap() < 15_000);
    }
    struct Capture<'a> {
        route: &'a Route,
        target: Option<u64>,
        frames: Vec<(u64, Vec<u8>, Vec<u8>)>,
        pcm: Vec<u8>,
        audio_start: Option<u64>,
        overlays: Overlays,
        assembly: Assembly,
    }
    impl Observer for Capture<'_> {
        fn seek_target(&self) -> Option<u64> {
            self.target
        }
        fn seek_ready(&mut self, tick: u64) -> io::Result<()> {
            self.target = Some(tick);
            Ok(())
        }
        fn nav(&mut self, nav: Nav) -> io::Result<()> {
            self.overlays.nav.push_back(nav);
            Ok(())
        }
        fn subpicture(&mut self, pts: Option<u64>, payload: &[u8]) -> io::Result<()> {
            if self
                .route
                .subpicture
                .is_some_and(|s| payload.first() == Some(&(0x20 + s)))
            {
                self.assembly.push(pts, &payload[1..], |pts, bytes| {
                    self.overlays.spu.push_back((pts, bytes));
                    Ok(())
                })?;
            }
            Ok(())
        }
        fn video(
            &mut self,
            frame: HostDecodedFrame,
            pts: VideoTimestamp,
            _: u16,
        ) -> io::Result<()> {
            self.overlays.update(pts.pts_90khz, 1);
            if self.target.is_some_and(|t| pts.pts_90khz * 8 < t) {
                return Ok(());
            }
            let mut pixels = Vec::new();
            write_visible_frame(&mut pixels, frame.layout, frame.frame.as_ref())?;
            self.overlays.invalidate();
            let overlay = self
                .overlays
                .render(
                    pts.pts_90khz,
                    (frame.layout.visible_width, frame.layout.visible_height),
                    &self.route.palette,
                    false,
                    true,
                )?
                .unwrap();
            self.frames.push((
                pts.pts_90khz,
                Sha256::digest(pixels).to_vec(),
                Sha256::digest(overlay).to_vec(),
            ));
            Ok(())
        }
        fn audio(&mut self, output: AudioOutput, samples: &[u8]) -> io::Result<()> {
            let skip = usize::try_from(
                self.target
                    .unwrap_or(0)
                    .saturating_sub(output.first_tick_720khz)
                    .div_ceil(15)
                    .min(output.sample_frames as u64),
            )
            .unwrap();
            if skip < output.sample_frames {
                self.audio_start
                    .get_or_insert(output.first_tick_720khz + skip as u64 * 15);
                self.pcm.extend_from_slice(&samples[skip * 4..]);
            }
            Ok(())
        }
    }
    fn capture(route: &Route, target: Option<u64>) -> Capture<'_> {
        Capture {
            route,
            target,
            frames: Vec::new(),
            pcm: Vec::new(),
            audio_start: None,
            overlays: Overlays::default(),
            assembly: Assembly::default(),
        }
    }
    #[test]
    #[ignore = "requires self-authored long ISO: DVDP4_NO_TMAP_ISO"]
    fn bounded_seek_matches_linear_decode_on_no_time_map_fixture() {
        let path = std::path::PathBuf::from(
            std::env::var_os("DVDP4_NO_TMAP_ISO").expect("set DVDP4_NO_TMAP_ISO"),
        );
        let mut nav = Navigator::open(&path).unwrap();
        nav.start().unwrap();
        let mut route = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap().unwrap();
        route.cells.truncate(1);
        let mut baseline = capture(&route, None);
        dvd_decode::decode_route(&path, &route, &mut baseline).unwrap();
        let origin = baseline.frames[0].0 * 8;
        let mut cache = Cache::default();
        for second in [10, 20] {
            let mut seek = capture(&route, Some(origin + second * 720_000));
            dvd_decode::decode_route_cached(&path, &route, &mut seek, &mut cache).unwrap();
            let tick = seek.target.unwrap();
            let expected: Vec<_> = baseline
                .frames
                .iter()
                .filter(|f| f.0 * 8 >= tick)
                .cloned()
                .collect();
            assert!(!expected.is_empty());
            assert_eq!(seek.frames, expected, "seek at {second} seconds");
            let skip = ((seek.audio_start.unwrap() - baseline.audio_start.unwrap()) / 15) as usize;
            assert_eq!(
                seek.pcm,
                baseline.pcm[skip * 4..],
                "seek at {second} seconds"
            );
        }
    }
    #[test]
    #[ignore = "requires generated subtitle ISO: DVDP4_SEEK_ISO"]
    fn generated_time_seeks_match_linear_video_audio_and_subtitles() {
        let path = std::path::PathBuf::from(
            std::env::var_os("DVDP4_SEEK_ISO").expect("set DVDP4_SEEK_ISO"),
        );
        let mut nav = Navigator::open(&path).unwrap();
        nav.start().unwrap();
        let route = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap().unwrap();
        let mut baseline = capture(&route, None);
        dvd_decode::decode_route(&path, &route, &mut baseline).unwrap();
        let origin = baseline.frames[0].0 * 8;
        let mut cache = Cache::default();
        for target in [origin + 3_000_007, origin + 720_007, 0, u64::MAX] {
            let mut seek = capture(&route, Some(target));
            dvd_decode::decode_route_cached(&path, &route, &mut seek, &mut cache).unwrap();
            let tick = seek.target.unwrap();
            let expected: Vec<_> = baseline
                .frames
                .iter()
                .filter(|f| f.0 * 8 >= tick)
                .cloned()
                .collect();
            assert!(!seek.frames.is_empty());
            assert_eq!(seek.frames, expected, "target {target}");
            let skip = (seek.audio_start.unwrap() - baseline.audio_start.unwrap()) / 15;
            let expected_pcm = &baseline.pcm[skip as usize * 4..];
            assert_eq!(seek.pcm.len(), expected_pcm.len());
            let max_error = seek
                .pcm
                .as_chunks::<2>()
                .0
                .iter()
                .zip(expected_pcm.as_chunks::<2>().0)
                .map(|(a, b)| {
                    (i32::from(i16::from_le_bytes(*a)) - i32::from(i16::from_le_bytes(*b))).abs()
                })
                .max()
                .unwrap_or(0);
            eprintln!("seek PCM max error={max_error} target={target}");
            // Restarting AC-3 resets its permitted independent dither sequence.
            // Eight S16 levels still reject a one-sample shift of this fixture tone.
            assert!(
                max_error <= 8,
                "PCM mismatch {max_error} at target {target}"
            );
        }
        let index = cache.index.as_ref().unwrap();
        assert!(index.fast_enabled());
        assert!(index.has_fast_anchor());
        let crate::dvd_navigation::Domain::Title(set) = route.position.domain else {
            panic!("fixture must select a title route");
        };
        let mut udf =
            UdfReader::mount(DvdBlockDevice::open(&DriveSpec::Image(path.clone())).unwrap())
                .unwrap();
        let files = crate::dvd_probe::vob_files(&mut udf, set).unwrap();
        let bounds = seek::scan_bounds(
            &route.cells,
            |sector, dst| {
                let (file, offset, count) =
                    dvd_decode::locate(&files, u64::from(sector), (dst.len() / 2048) as u64)?;
                let bytes = count as usize * 2048;
                udf.read_file_blocks(files[file], offset, &mut dst[..bytes])
                    .map_err(invalid)?;
                Ok(bytes)
            },
            || Ok(()),
        )
        .unwrap()
        .unwrap();
        for target in [origin + 3_000_007, origin + 720_007, 0, u64::MAX] {
            assert_eq!(bounds.clamp(target), index.plan(target).unwrap().0);
        }
    }
}
