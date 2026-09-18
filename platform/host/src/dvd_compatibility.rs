//! Optional local-media checks. No media bytes enter the repository.
use super::*;
use crate::{
    dvd_decode::{self, Observer},
    dvd_overlay::{Assembly, Overlays},
};
use dvd_p4_host::HostDecodedFrame;
use dvd_p4_player_core::VideoTimestamp;

struct Sample<'a> {
    route: &'a Route,
    frames: usize,
    audio: usize,
    last: Option<u64>,
    overlays: Overlays,
    assembly: Assembly,
}
impl Observer for Sample<'_> {
    fn poll(&mut self) -> io::Result<()> {
        if self.frames >= 120 {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "compatibility sample complete",
            ))
        } else {
            Ok(())
        }
    }
    fn nav(&mut self, nav: dvd_p4_dvd_menu::nav::Nav) -> io::Result<()> {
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
    fn video(&mut self, frame: HostDecodedFrame, pts: VideoTimestamp, _: u16) -> io::Result<()> {
        if self.last.is_some_and(|last| last >= pts.pts_90khz) {
            return Err(io::Error::other("non-increasing presentation timestamps"));
        }
        self.last = Some(pts.pts_90khz);
        self.frames += 1;
        self.overlays.update(pts.pts_90khz, 1);
        self.overlays.render(
            pts.pts_90khz,
            (frame.layout.visible_width, frame.layout.visible_height),
            &self.route.palette,
            false,
            self.route.subtitles_enabled,
        )?;
        Ok(())
    }
    fn audio(&mut self, output: crate::dvd_audio::AudioOutput, _: &[u8]) -> io::Result<()> {
        self.audio += output.sample_frames;
        Ok(())
    }
}
fn sample(path: &Path, route: &Route) -> Result<()> {
    let mut capture = Sample {
        route,
        frames: 0,
        audio: 0,
        last: None,
        overlays: Overlays::default(),
        assembly: Assembly::default(),
    };
    let outcome = dvd_decode::decode_route(path, route, &mut capture);
    let complete = outcome.is_ok();
    if let Err(error) = outcome
        && !error
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted && capture.frames >= 120)
    {
        return Err(error);
    }
    if complete {
        capture.assembly.finish()?;
    }
    if capture.frames == 0 {
        return Err("no decoded pictures".into());
    }
    eprintln!(
        "compat position={:?} frames={} audio_samples={} complete={complete}",
        route.position, capture.frames, capture.audio
    );
    Ok(())
}

#[test]
#[ignore = "requires local ISO: DVDP4_COMPAT_ISO"]
fn local_iso_first_play_and_chapter_entries() {
    let path = std::path::PathBuf::from(
        std::env::var_os("DVDP4_COMPAT_ISO").expect("set DVDP4_COMPAT_ISO"),
    );
    let mut nav = Navigator::open(&path).unwrap();
    let mut failures = Vec::new();
    let first = nav
        .start()
        .and_then(|route| sample(&path, &route.ok_or("first-play has no route")?));
    if let Err(e) = first {
        failures.push(format!("first-play: {e}"));
    }
    let titles = nav.manager().unwrap().title_count();
    for title in 1..=titles {
        let chapters = nav.manager().unwrap().title(title).unwrap().chapters;
        for chapter in 1..=chapters {
            let result = (|| -> Result<()> {
                let mut nav = Navigator::open(&path)?;
                nav.title(false, u8::try_from(title)?, chapter)?;
                let route = nav
                    .follow(Action::Continue, true)?
                    .ok_or("chapter has no route")?;
                sample(&path, &route)
            })();
            if let Err(e) = result {
                failures.push(format!("title={title} chapter={chapter}: {e}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "requires local ISO: DVDP4_COMPAT_ISO"]
fn local_iso_menu_return_is_optional() {
    let path = std::path::PathBuf::from(
        std::env::var_os("DVDP4_COMPAT_ISO").expect("set DVDP4_COMPAT_ISO"),
    );
    let mut nav = Navigator::open(&path).unwrap();
    nav.title(false, 1, 1).unwrap();
    let title = nav.follow(Action::Continue, true).unwrap().unwrap();
    let returned = nav
        .menu(720_000)
        .expect("M must not terminate a title-only disc");
    if returned.is_some() {
        let resumed = nav.activate([0x20, 1, 0, 0, 0, 0, 0, 16]).unwrap().unwrap();
        assert_eq!(resumed.position.domain, title.position.domain);
        assert_eq!(nav.resume_tick, Some(720_000));
    } else {
        assert_eq!(nav.position.domain, title.position.domain);
        assert!(nav.resume.is_none());
        assert!(nav.resume_tick.is_none());
    }
}

#[test]
fn absent_menu_preserves_title_and_resume_state() {
    // Independent literal IFO offsets; docs/DVD_FORMATS.md, IFO source clauses.
    let mut bytes = vec![0; 6144];
    bytes[..12].copy_from_slice(b"DVDVIDEO-VTS");
    for (at, value) in [
        (28, 2_u32),
        (128, 1023),
        (200, 1),
        (204, 2),
        (2052, 15),
        (2056, 12),
        (4100, 283),
        (4108, 16),
    ] {
        bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
    for (at, value) in [
        (2048, 1_u16),
        (2060, 1),
        (2062, 1),
        (4096, 1),
        (4342, 236),
        (4344, 240),
        (4346, 264),
        (4376, 1),
    ] {
        bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
    }
    bytes[4114] = 1; // Program count.
    bytes[4115] = 1; // Cell count.
    bytes[4348] = 1; // Program enters cell 1.
    bytes[4379] = 1; // Cell identity.
    TitleSet::parse(&bytes).unwrap();
    let position = Position {
        domain: Domain::Title(1),
        pgc: 1,
        first_cell: 1,
        title: 1,
        chapter: 1,
    };
    let mut nav = Navigator {
        manager: Vec::new(),
        sets: vec![bytes],
        machine: Machine::default(),
        stopped: false,
        position,
        resume: Some((position, 123)),
        resume_tick: Some(456),
    };
    for _ in 0..2 {
        assert!(nav.menu(720_000).unwrap().is_none());
        assert_eq!(format!("{:?}", nav.position), format!("{position:?}"));
        assert_eq!(nav.resume.unwrap().1, 123);
        assert_eq!(nav.resume_tick, Some(456));
        assert!(!nav.stopped);
    }
}
