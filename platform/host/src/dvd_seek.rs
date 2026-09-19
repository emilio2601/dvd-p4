//! Host-owned seek metadata. Sources and bounds: docs/SEEKING.md.
use crate::{dvd_decode::Observer, dvd_overlay::Assembly, udf_probe::FileBlockDevice};
use dvd_p4_dvd_ifo::Cell;
use dvd_p4_dvd_menu::nav::Nav;
use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};
use dvd_p4_mpeg2::{StartCodeUnitAssembler, parse_group_header};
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
}
struct Entry {
    sector: u32,
    start: u64,
    end: u64,
    es: u64,
    sequence: bool,
    safe: Option<bool>,
    clean_spu: bool,
}
struct Subtitle {
    sector: u32,
    pts: u64,
    stream: u8,
    bytes: Vec<u8>,
}
struct Index {
    entries: Vec<Entry>,
    subtitles: Vec<Subtitle>,
    fast: bool,
}
impl Index {
    fn plan(&self, target: u64) -> Option<(u64, Option<&Entry>)> {
        let first = self.entries.first()?;
        let last = self.entries.last()?;
        let tick = target.clamp(
            first.start * 8,
            last.end.saturating_sub(9_000).max(last.start) * 8,
        );
        let anchor =
            self.fast
                .then(|| {
                    self.entries.iter().rev().find(|e| {
                        e.safe == Some(true) && e.start <= (tick / 8).saturating_sub(90_000)
                    })
                })
                .flatten();
        Some((tick, anchor))
    }
}
impl Cache {
    pub fn prepare(
        &mut self,
        udf: &mut UdfReader<FileBlockDevice>,
        files: &[UdfFile],
        cells: &[Cell],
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
        if self.key != key || self.index.is_none() {
            let index = match build(udf, files, cells, observer) {
                Ok(index) => index,
                Err(error) => {
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted)
                    {
                        return Err(error);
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
        for spu in &index.subtitles {
            observer.poll()?;
            if spu.sector < anchor.sector {
                let mut bytes = Vec::with_capacity(spu.bytes.len() + 1);
                bytes.push(spu.stream);
                bytes.extend_from_slice(&spu.bytes);
                observer.subpicture(Some(spu.pts), &bytes)?;
            }
        }
        eprintln!(
            "local indexed seek tick={tick} sector={} preroll_pts={} entries={}",
            anchor.sector,
            anchor.start,
            index.entries.len()
        );
        Ok(Some(anchor.sector))
    }
}
#[allow(clippy::too_many_lines)] // Keep sector, PS, and ES boundary state in one bounded scan.
fn build(
    udf: &mut UdfReader<FileBlockDevice>,
    files: &[UdfFile],
    cells: &[Cell],
    observer: &mut dyn Observer,
) -> Result<Index> {
    let mut index = Index {
        entries: Vec::new(),
        subtitles: Vec::new(),
        fast: true,
    };
    let mut storage = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut storage);
    let mut units = StartCodeUnitAssembler::new(4 * 1024 * 1024);
    let mut assemblies: [Assembly; 32] = std::array::from_fn(|_| Assembly::default());
    let mut saved_bytes = 0_usize;
    let mut input = vec![0; 32 * 2048];
    let mut video_offset = 0_u64;
    for cell in cells {
        let mut sector = u64::from(cell.first_sector.0);
        while sector <= u64::from(cell.last_sector.0) {
            observer.poll()?;
            let (file, offset, count) = crate::dvd_decode::locate(
                files,
                sector,
                (u64::from(cell.last_sector.0) + 1 - sector).min(32),
            )?;
            let bytes = count as usize * 2048;
            udf.read_file_blocks(files[file], offset, &mut input[..bytes])
                .map_err(invalid)?;
            for (n, block) in input[..bytes].as_chunks::<2048>().0.iter().enumerate() {
                let absolute = u32::try_from(sector + n as u64)?;
                if let Some(nav) = Nav::sector(block).map_err(invalid)? {
                    if nav.sector != absolute
                        || nav.end_sector > cell.last_sector.0
                        || nav.vob != cell.vob_id
                        || nav.cell != cell.cell_id
                    {
                        return Err(invalid("NAV/IFO mismatch").into());
                    }
                    if nav.end <= nav.start
                        || index
                            .entries
                            .last()
                            .is_some_and(|e| e.start >= u64::from(nav.start))
                    {
                        return Err(invalid("non-monotonic NAV time").into());
                    }
                    if index.entries.len() >= 65_536 {
                        return Err(invalid("entry limit").into());
                    }
                    index.entries.push(Entry {
                        sector: absolute,
                        start: u64::from(nav.start),
                        end: u64::from(nav.end),
                        es: video_offset,
                        sequence: false,
                        safe: None,
                        clean_spu: assemblies.iter().all(|a| a.finish().is_ok()),
                    });
                }
                let mut used = 0;
                while used < block.len() {
                    let progress = parser.push(&block[used..]);
                    used += progress.consumed;
                    match progress.status {
                        Status::NeedInput => break,
                        Status::Error(e) => return Err(invalid(e).into()),
                        Status::Event(Event::Video { payload, .. }) => {
                            units
                                .push(payload, |unit| {
                                    if unit.start_code.code == 0xb2
                                        && unit.payload.starts_with(b"CC")
                                    {
                                        index.fast = false;
                                    }
                                    let at = index
                                        .entries
                                        .partition_point(|e| e.es <= unit.start_code.prefix_offset);
                                    if let Some(entry) =
                                        at.checked_sub(1).and_then(|i| index.entries.get_mut(i))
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
                            if let Some(&id) =
                                payload.first().filter(|&&id| (0x20..=0x3f).contains(&id))
                            {
                                assemblies[usize::from(id - 0x20)].push(
                                    pts_90khz,
                                    &payload[1..],
                                    |pts, bytes| {
                                        saved_bytes = saved_bytes.saturating_add(bytes.len());
                                        if saved_bytes <= 16 * 1024 * 1024 {
                                            index.subtitles.push(Subtitle {
                                                sector: absolute,
                                                pts,
                                                stream: id,
                                                bytes,
                                            });
                                        } else {
                                            index.fast = false;
                                            index.subtitles.clear();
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
            sector += u64::from(count);
        }
        parser.finish().map_err(invalid)?;
    }
    eprintln!(
        "local seek index entries={} fast={} subtitle_bytes={saved_bytes}",
        index.entries.len(),
        index.fast
    );
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dvd_audio::AudioOutput,
        dvd_decode,
        dvd_navigation::{Navigator, Route},
        dvd_overlay::Overlays,
    };
    use dvd_p4_host::{HostDecodedFrame, write_visible_frame};
    use dvd_p4_player_core::VideoTimestamp;
    use sha2::{Digest, Sha256};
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
    fn plan_clamps_and_uses_only_safe_earlier_entries() {
        let mut index = Index {
            entries: Vec::new(),
            subtitles: Vec::new(),
            fast: true,
        };
        assert!(index.plan(0).is_none());
        for (n, safe) in [true, false, true, false, true].into_iter().enumerate() {
            let start = 9_000 + n as u64 * 45_000;
            index.entries.push(Entry {
                sector: u32::try_from(n + 1).unwrap() * 10,
                start,
                end: start + 45_000,
                es: n as u64 * 1000,
                sequence: true,
                safe: Some(safe),
                clean_spu: true,
            });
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
        assert!(index.fast);
        assert!(index.entries.iter().skip(1).any(|e| e.safe == Some(true)));
    }
}
