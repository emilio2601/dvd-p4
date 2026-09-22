//! Optional local-media checks. No media bytes enter the repository.
use super::*;
use crate::dvd_decode::{self, Observer};
use dvd_p4_host::HostDecodedFrame;
use dvd_p4_player_core::VideoTimestamp;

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
