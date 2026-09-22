//! Host I/O adapter for shared seek metadata. Sources and bounds: docs/SEEKING.md.
use crate::{dvd_decode::Observer, dvd_source::DvdBlockDevice};
use dvd_p4_dvd_ifo::Cell;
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
}
impl Cache {
    pub fn prepare(
        &mut self,
        udf: &mut UdfReader<DvdBlockDevice>,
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
