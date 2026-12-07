//! Host loader for shared DVD navigation; title-set IFOs load on demand.
use crate::{dvd_metadata, dvd_source::DvdBlockDevice};
use dvd_p4_dvd_menu::vm::Action;
use dvd_p4_host::drive::DriveSpec;
pub(crate) use dvd_p4_playback::navigation::{Domain, Route};
use dvd_p4_udf::{MountMetadata, UdfReader};
#[cfg(test)]
use std::path::Path;
use std::{error::Error, io, sync::Arc};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Inner = dvd_p4_playback::navigation::Navigator<Arc<[u8]>>;
fn invalid(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{e:?}"))
}

pub(crate) struct Navigator {
    inner: Inner,
    pub(crate) metadata: dvd_metadata::Shared,
    source: DriveSpec,
    mount: MountMetadata,
    loader: Option<UdfReader<DvdBlockDevice>>,
}
impl std::ops::Deref for Navigator {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.inner
    }
}
impl std::ops::DerefMut for Navigator {
    fn deref_mut(&mut self) -> &mut Inner {
        &mut self.inner
    }
}
impl Navigator {
    #[cfg(test)]
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_source(&DriveSpec::Image(path.to_path_buf()))
    }
    #[cfg(test)]
    pub fn open_source(source: &DriveSpec) -> Result<Self> {
        Self::open_source_with_progress(source, |_| {}).map(|(nav, _)| nav)
    }
    pub fn open_source_with_progress(
        source: &DriveSpec,
        mut progress: impl FnMut(&'static str),
    ) -> Result<(Self, UdfReader<DvdBlockDevice>)> {
        let device = DvdBlockDevice::open(source)?;
        progress("drive open");
        let mut udf = UdfReader::mount(device).map_err(invalid)?;
        progress("UDF mounted");
        let metadata = dvd_metadata::Shared::default();
        let manager = metadata.lock().map_err(invalid)?.load(&mut udf, 0)?;
        let mut inner = Inner::from_manager(manager, 32 * 1024 * 1024)?;
        let region = udf
            .device_mut()
            .player_region(u8::try_from(inner.machine.system[20]).map_err(invalid)?)?;
        inner.set_player_region(region)?;
        inner.machine.seed_random(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .subsec_nanos(),
        );
        progress("manager IFO ready; title sets load on demand");
        let mount = udf.mount_metadata();
        Ok((
            Self {
                inner,
                metadata,
                source: source.clone(),
                mount,
                loader: None,
            },
            udf,
        ))
    }
    fn step<T>(&mut self, operation: impl FnMut(&mut Inner) -> Result<T>) -> Result<T> {
        let Self {
            inner,
            metadata,
            source,
            mount,
            loader,
        } = self;
        inner.resolve(operation, |set| {
            // Independent read handle: a menu action must not wait for the bounded
            // decode worker to finish a route. CSS/authentication stays handle-local.
            if loader.is_none() {
                *loader = Some(
                    UdfReader::from_mount_metadata(DvdBlockDevice::open(source)?, *mount)
                        .map_err(invalid)?,
                );
            }
            metadata
                .lock()
                .map_err(invalid)?
                .load(loader.as_mut().expect("loader installed"), set)
        })
    }
    pub fn start(&mut self) -> Result<Option<Route>> {
        self.step(Inner::start)
    }
    pub fn title(&mut self, local: bool, number: u8, chapter: u16) -> Result<()> {
        self.step(|nav| nav.title(local, number, chapter))
    }
    pub fn follow(&mut self, action: Action, pre: bool) -> Result<Option<Route>> {
        self.step(|nav| nav.follow(action, pre))
    }
    pub fn activate(&mut self, command: [u8; 8]) -> Result<Option<Route>> {
        self.step(|nav| nav.activate(command))
    }
    pub fn menu(&mut self, tick: u64) -> Result<Option<Route>> {
        self.step(|nav| nav.menu(tick))
    }
    pub fn subtitles(&mut self, toggle: bool, tick: u64) -> Result<Option<Route>> {
        self.step(|nav| nav.subtitles(toggle, tick))
    }
    pub fn end(&mut self, route: &Route) -> Result<Option<Route>> {
        self.step(|nav| nav.end(route))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dvd_decode::{self, Observer},
        dvd_overlay::{Assembly, Overlays},
    };
    use dvd_p4_dvd_menu::nav::Nav;
    use dvd_p4_host::HostDecodedFrame;
    use dvd_p4_player_core::VideoTimestamp;
    struct Capture {
        overlays: Overlays,
        assembly: Assembly,
        stream: Option<u8>,
        frames: u32,
        audio: u64,
        first: Option<u64>,
    }
    impl Observer for Capture {
        fn nav(&mut self, nav: Nav) -> io::Result<()> {
            self.overlays.nav.push_back(nav);
            Ok(())
        }
        fn subpicture(&mut self, pts: Option<u64>, payload: &[u8]) -> io::Result<()> {
            if self
                .stream
                .is_some_and(|s| payload.first() == Some(&(0x20 + s)))
            {
                self.assembly.push(pts, &payload[1..], |time, bytes| {
                    self.overlays.spu.push_back((time, bytes));
                    Ok(())
                })?;
            }
            Ok(())
        }
        fn video(&mut self, _: HostDecodedFrame, pts: VideoTimestamp, _: u16) -> io::Result<()> {
            self.first.get_or_insert(pts.pts_90khz);
            self.frames += 1;
            Ok(())
        }
        fn audio(&mut self, output: crate::dvd_audio::AudioOutput, _: &[u8]) -> io::Result<()> {
            self.audio += output.sample_frames as u64;
            Ok(())
        }
    }
    fn decode(path: &Path, route: &Route) -> Capture {
        let mut output = Capture {
            overlays: Overlays::default(),
            assembly: Assembly::default(),
            stream: route.subpicture,
            frames: 0,
            audio: 0,
            first: None,
        };
        dvd_decode::decode_route(path, route, &mut output).unwrap();
        output.assembly.finish().unwrap();
        output.overlays.update(output.first.unwrap(), 1);
        output
    }
    #[test]
    #[ignore = "requires generated subtitle disc: DVDP4_SUBTITLE_ISO"]
    fn generated_subtitle_selection_timing_and_resume() {
        let path = std::path::PathBuf::from(
            std::env::var_os("DVDP4_SUBTITLE_ISO").expect("set DVDP4_SUBTITLE_ISO"),
        );
        let mut nav = Navigator::open(&path).unwrap();
        nav.start().unwrap();
        let title = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap().unwrap();
        assert!(title.subtitles_enabled);
        assert!(title.subtitle_label.contains("EN"));
        assert_eq!(title.subpicture, Some(0));
        let mut output = decode(&path, &title);
        assert_eq!(output.overlays.spu.len(), 3);
        let units: Vec<_> = output.overlays.spu.iter().cloned().collect();
        assert!(units.windows(2).all(|w| w[0].0 < w[1].0));
        for (i, (pts, bytes)) in units.iter().enumerate() {
            let unit = dvd_p4_dvd_menu::spu::Unit::parse(bytes).unwrap();
            assert_eq!(unit.state(0).unwrap().forced, i == 1);
            output.overlays.update(*pts, 1);
            let rgba = output
                .overlays
                .render(*pts, (720, 480), &title.palette, false, false)
                .unwrap()
                .unwrap();
            assert_eq!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0), i == 1);
            let rgba = output
                .overlays
                .render(*pts, (720, 480), &title.palette, false, true)
                .unwrap()
                .unwrap();
            assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        }
        let tick = (units[2].0 + 90_000) * 8;
        let french = nav.subtitles(false, tick).unwrap().unwrap();
        assert_eq!(french.subpicture, Some(1));
        assert!(french.subtitle_label.contains("FR"));
        assert_eq!(nav.resume_tick, Some(tick));
        let mut french_output = decode(&path, &french);
        french_output.overlays.update(tick / 8, 1);
        let rgba = french_output
            .overlays
            .render(tick / 8, (720, 480), &french.palette, false, true)
            .unwrap()
            .unwrap();
        assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        let off = nav.subtitles(false, tick).unwrap().unwrap();
        assert_eq!(off.subpicture, Some(1));
        assert!(!off.subtitles_enabled);
        let on = nav.subtitles(true, tick).unwrap().unwrap();
        assert!(on.subtitles_enabled);
        assert_eq!(on.subpicture, Some(1));
        nav.menu(tick).unwrap();
        let resumed = nav.activate([0x20, 1, 0, 0, 0, 0, 0, 16]).unwrap().unwrap();
        assert_eq!(resumed.subpicture, Some(1));
        assert!(resumed.subtitles_enabled);
        assert_eq!(nav.resume_tick, Some(tick));
        nav.subtitles(false, tick).unwrap(); // Off after last track.
        assert_eq!(
            nav.subtitles(false, tick).unwrap().unwrap().subpicture,
            Some(0)
        );
        nav.machine.system[2] = 62;
        assert_eq!(nav.route().unwrap().subpicture, None);
        nav.machine.system[2] = 63;
        assert!(nav.route().is_err());
    }
    #[test]
    #[ignore = "requires a generated disc: DVDP4_MENU_ISO"]
    fn generated_menu_disc_navigation_and_overlays() {
        let path = std::path::PathBuf::from(
            std::env::var_os("DVDP4_MENU_ISO").expect("set DVDP4_MENU_ISO"),
        );
        let mut nav = Navigator::open(&path).unwrap();
        let root = nav.start().unwrap().unwrap();
        assert_eq!(root.position.domain, Domain::Menu(1));
        assert_eq!(root.position.pgc, 1);
        assert_eq!(nav.still(&root).unwrap(), 255);
        let mut output = decode(&path, &root);
        assert_eq!(output.frames, 60);
        assert_eq!(output.audio, 0);
        let h = output.overlays.highlights.clone().unwrap();
        assert_eq!(h.count, 4);
        let rgba = output
            .overlays
            .render(
                output.first.unwrap(),
                (720, 480),
                &root.palette,
                false,
                true,
            )
            .unwrap()
            .unwrap();
        assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        let selected = output
            .overlays
            .input(
                dvd_p4_playback::overlay::MenuInputContext {
                    pts_90khz: output.first.unwrap(),
                    pgc_prohibited: root.prohibited,
                    paused: false,
                    action_pending: false,
                },
                dvd_p4_playback::overlay::MenuInput::Select {
                    button: 3,
                    activate: true,
                },
            )
            .unwrap();
        assert_eq!(selected.button, 3);
        let audio = nav.activate(selected.action.unwrap()).unwrap().unwrap();
        assert_eq!(audio.position.pgc, 3);
        let output = decode(&path, &audio);
        let h_audio = output.overlays.highlights.unwrap();
        let root = nav
            .activate(h_audio.button(2).unwrap().command)
            .unwrap()
            .unwrap();
        assert_eq!(nav.machine.system[1], 1);
        assert_eq!(root.position.pgc, 1);
        let chapters = nav.activate(h.button(2).unwrap().command).unwrap().unwrap();
        assert_eq!(chapters.position.pgc, 2);
        assert_eq!(nav.still(&chapters).unwrap(), 0);
        let output = decode(&path, &chapters);
        let h_chapter = output.overlays.highlights.unwrap();
        let looped = nav.end(&chapters).unwrap().unwrap();
        assert_eq!(looped.position.pgc, 2);
        let title = nav
            .activate(h_chapter.button(2).unwrap().command)
            .unwrap()
            .unwrap();
        assert_eq!(title.position.chapter, 2);
        assert_eq!(title.audio.unwrap().stream_number, 1);
        let output = decode(&path, &title);
        assert!(output.frames >= 80 && output.frames <= 100);
        assert!(output.audio > 100_000);
        let pts = output.first.unwrap() + 90_000;
        let menu = nav.menu(pts * 8).unwrap().unwrap();
        assert_eq!(menu.position.pgc, 1);
        let resumed = nav.activate(h.button(4).unwrap().command).unwrap().unwrap();
        assert_eq!(resumed.position.domain, Domain::Title(1));
        assert_eq!(resumed.position.first_cell, title.position.first_cell);
        assert_eq!(nav.resume_tick, Some(pts * 8));
        let post = nav.end(&resumed).unwrap().unwrap();
        assert_eq!(post.position.domain, Domain::Menu(1));
    }
}

#[cfg(test)]
#[path = "dvd_compatibility.rs"]
mod compatibility;
