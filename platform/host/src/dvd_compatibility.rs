//! Optional local-media checks. No media bytes enter the repository.
use super::*;
use crate::dvd_decode::{self, Observer};
use dvd_p4_host::HostDecodedFrame;
use dvd_p4_player_core::VideoTimestamp;

use dvd_p4_playback::overlay::{MenuInput, MenuInputContext, Overlays};
use std::time::{Duration, Instant};

struct NumericMenuProbe {
    frames: usize,
    checked: bool,
    prohibited: u32,
    limit: bool,
    deadline: Instant,
    overlays: Overlays,
}
impl Observer for NumericMenuProbe {
    fn poll(&mut self) -> io::Result<()> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "menu probe deadline",
            ));
        }
        if self.frames >= 60 {
            self.limit = true;
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "menu probe complete",
            ));
        }
        Ok(())
    }
    fn nav(&mut self, nav: dvd_p4_dvd_menu::nav::Nav) -> io::Result<()> {
        self.overlays.nav.push_back(nav);
        Ok(())
    }
    fn video(&mut self, _: HostDecodedFrame, pts: VideoTimestamp, _: u16) -> io::Result<()> {
        use dvd_p4_companion_protocol::PayloadCodec;
        self.frames += 1;
        self.overlays.update(pts.pts_90khz, 1);
        if !self.checked
            && let Some(highlights) = self.overlays.active(pts.pts_90khz)
        {
            let offset = highlights.number_offset;
            assert_ne!(offset, 0, "select a menu with a nonzero button offset");
            for local in 1..=5 {
                let number = u16::from(offset) + u16::from(local);
                let input = dvd_p4_companion_protocol::NavInput {
                    epoch: 1,
                    action: dvd_p4_companion_protocol::NavAction::Numeric(number),
                };
                assert_eq!(
                    dvd_p4_companion_protocol::NavInput::decode(&input.encode()),
                    Ok(input)
                );
                let selection = self
                    .overlays
                    .input(
                        MenuInputContext {
                            pts_90khz: pts.pts_90khz,
                            pgc_prohibited: self.prohibited,
                            paused: false,
                            action_pending: false,
                        },
                        MenuInput::Numeric {
                            number,
                            activate: true,
                        },
                    )
                    .expect("numeric selection");
                assert_eq!(selection.button, local);
                assert_eq!(
                    dvd_p4_dvd_menu::vm::Machine::default().execute(selection.action.unwrap()),
                    Ok(Action::Title {
                        local: true,
                        title: 1,
                        chapter: number
                    })
                );
            }
            self.checked = true;
        }
        self.poll()
    }
}

/// Read-only, bounded regression for local chapter menus named by the operator.
#[test]
#[ignore = "requires DVDP4_BUTTON_DEVICE, DVDP4_BUTTON_SET, DVDP4_BUTTON_PGCS and CSS environment"]
fn local_drive_numeric_menu_pages() {
    let source = DriveSpec::parse(
        &std::env::var_os("DVDP4_BUTTON_DEVICE").expect("set DVDP4_BUTTON_DEVICE"),
    )
    .unwrap();
    let set: u8 = std::env::var("DVDP4_BUTTON_SET")
        .expect("set DVDP4_BUTTON_SET")
        .parse()
        .unwrap();
    assert!((1..=99).contains(&set));
    let pgcs: Vec<u16> = std::env::var("DVDP4_BUTTON_PGCS")
        .expect("set DVDP4_BUTTON_PGCS")
        .split(',')
        .map(|number| number.parse().unwrap())
        .collect();
    assert!(!pgcs.is_empty() && pgcs.len() <= 64);
    let (mut nav, mut udf) = Navigator::open_source_with_progress(&source, |_| {}).unwrap();
    for pgc in pgcs {
        nav.position.domain = Domain::Menu(set);
        nav.position.pgc = pgc;
        nav.position.first_cell = 1;
        let route = nav.route().unwrap();
        let mut probe = NumericMenuProbe {
            frames: 0,
            checked: false,
            prohibited: route.prohibited,
            limit: false,
            deadline: Instant::now() + Duration::from_secs(60),
            overlays: Overlays::default(),
        };
        let result = dvd_decode::decode_route_cached_udf(
            &mut udf,
            &route,
            &mut probe,
            &mut crate::dvd_seek::Cache::default(),
        );
        assert!(result.is_ok() || probe.limit, "PGC {pgc}: {result:?}");
        assert!(probe.checked, "PGC {pgc}: no numeric highlights reached");
        eprintln!(
            "numeric menu set={set} pgc={pgc} pictures={} chapter_buttons=5 passed",
            probe.frames
        );
    }
}

struct Sample<'a> {
    route: &'a Route,
    frames: usize,
    audio: usize,
    last: Option<u64>,
    subtitles: dvd_p4_playback::overlay::SubtitlePipeline,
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
        self.subtitles.push_nav(nav)
    }
    fn subpicture(&mut self, pts: Option<u64>, payload: &[u8]) -> io::Result<()> {
        self.subtitles.push(pts, payload)
    }

    fn video(&mut self, frame: HostDecodedFrame, pts: VideoTimestamp, _: u16) -> io::Result<()> {
        if self.last.is_some_and(|last| last >= pts.pts_90khz) {
            return Err(io::Error::other("non-increasing presentation timestamps"));
        }
        self.last = Some(pts.pts_90khz);
        self.frames += 1;
        self.subtitles.update(pts.pts_90khz, 1);
        self.subtitles.render(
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
        subtitles: dvd_p4_playback::overlay::SubtitlePipeline::new(route.subpicture, 128 * 1024)?,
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
        capture.subtitles.finish()?;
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
        assert!(nav.resume_point().is_none());
        assert!(nav.resume_tick.is_none());
    }
}

#[test]
#[ignore = "requires authored menu-return ISO: DVDP4_MENU_RETURN_ISO"]
fn local_authored_iso_direct_title_runs_post_command() {
    let path = std::path::PathBuf::from(
        std::env::var_os("DVDP4_MENU_RETURN_ISO").expect("set DVDP4_MENU_RETURN_ISO"),
    );
    let mut nav = Navigator::open(&path).unwrap();
    nav.title(false, 1, 1).unwrap();
    let movie = nav.follow(Action::Continue, true).unwrap().unwrap();
    assert_eq!(movie.position.domain, Domain::Title(1));
    let menu = nav.end(&movie).unwrap().unwrap();
    assert_eq!(menu.position.domain, Domain::Menu(1));

    let mut nav = Navigator::open(&path).unwrap();
    assert_eq!(
        nav.title(false, 2, 1).unwrap_err().to_string(),
        "title 2 does not exist; disc has 1 title"
    );
}

#[test]
#[ignore = "requires authored ISO: DVDP4_COMPAT_ISO"]
fn local_authored_iso_chapters_and_subtitle_palette() {
    let path = std::path::PathBuf::from(
        std::env::var_os("DVDP4_COMPAT_ISO").expect("set DVDP4_COMPAT_ISO"),
    );
    let mut nav = Navigator::open(&path).unwrap();
    nav.start().unwrap();
    nav.title(false, 1, 1).unwrap();
    assert_eq!(nav.chapter_count().unwrap(), 19);
    let first = nav.route().unwrap();
    assert_eq!(first.position.chapter, 1);
    assert_eq!(first.subpicture, Some(0));
    let luma = |index: usize| (first.palette[index] >> 16) & 255;
    assert!(luma(1) > luma(0) && luma(0) > luma(2));
    assert_eq!(
        &first.palette[..3],
        &[0x0077_8080, 0x00ca_8080, 0x0025_8080]
    );
    nav.title(false, 1, 2).unwrap();
    assert_eq!(nav.route().unwrap().position.chapter, 2);
}

#[test]
#[ignore = "requires authored ISO: DVDP4_COMPAT_ISO"]
fn local_authored_iso_renders_english_subtitle() {
    struct SubtitleCheck {
        pipeline: dvd_p4_playback::overlay::SubtitlePipeline,
        palette: [u32; 16],
        frames: usize,
        found: bool,
    }
    impl Observer for SubtitleCheck {
        fn poll(&mut self) -> io::Result<()> {
            if self.found || self.frames >= 600 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        }
        fn nav(&mut self, nav: dvd_p4_dvd_menu::nav::Nav) -> io::Result<()> {
            self.pipeline.push_nav(nav)
        }
        fn subpicture(&mut self, pts: Option<u64>, payload: &[u8]) -> io::Result<()> {
            self.pipeline.push(pts, payload)
        }
        fn video(
            &mut self,
            frame: HostDecodedFrame,
            pts: VideoTimestamp,
            _: u16,
        ) -> io::Result<()> {
            self.frames += 1;
            self.pipeline.update(pts.pts_90khz, 1);
            if let Some(canvas) = self.pipeline.render(
                pts.pts_90khz,
                (frame.layout.visible_width, frame.layout.visible_height),
                &self.palette,
                false,
                true,
            )? {
                self.found = canvas
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[3] > 128 && pixel[0] > 180 && pixel[1] > 180);
            }
            Ok(())
        }
    }
    let path = std::path::PathBuf::from(
        std::env::var_os("DVDP4_COMPAT_ISO").expect("set DVDP4_COMPAT_ISO"),
    );
    let mut nav = Navigator::open(&path).unwrap();
    nav.start().unwrap();
    nav.title(false, 1, 1).unwrap();
    let route = nav.route().unwrap();
    assert_eq!(route.subpicture, Some(0));
    let mut sample = SubtitleCheck {
        pipeline: dvd_p4_playback::overlay::SubtitlePipeline::new(route.subpicture, 128 * 1024)
            .unwrap(),
        palette: route.palette,
        frames: 0,
        found: false,
    };
    let result = dvd_decode::decode_route(&path, &route, &mut sample);
    assert!(result.is_err());
    assert!(
        sample.found,
        "no light English subtitle in first 600 frames"
    );
}
