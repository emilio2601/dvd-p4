//! Metadata-backed local navigation. Format interpretation stays in portable crates.
use crate::{dvd_probe::read_ifo, udf_probe::FileBlockDevice};
use dvd_p4_dvd_ifo::{AudioStream, Cell, ProgramChain, TitleSet, VideoAttributes, VideoManager};
use dvd_p4_dvd_menu::vm::{Action, Machine};
use dvd_p4_udf::UdfReader;
use std::{error::Error, io, path::Path};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn invalid(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{e:?}"))
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Domain {
    Manager,
    Menu(u8),
    Title(u8),
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct Position {
    pub domain: Domain,
    pub pgc: u16,
    pub first_cell: u8,
    pub title: u16,
    pub chapter: u16,
}
#[derive(Clone, Debug)]
pub(crate) struct Route {
    pub position: Position,
    pub cells: Vec<Cell>,
    pub video: VideoAttributes,
    pub audio: Option<AudioStream>,
    pub subpicture: Option<u8>,
    pub palette: [u32; 16],
    pub prohibited: u32,
}

pub(crate) struct Navigator {
    manager: Vec<u8>,
    sets: Vec<Vec<u8>>,
    pub machine: Machine,
    pub stopped: bool,
    pub position: Position,
    resume: Option<(Position, u64)>,
    pub resume_tick: Option<u64>,
}
impl Navigator {
    pub fn open(path: &Path) -> Result<Self> {
        let mut udf = UdfReader::mount(FileBlockDevice::open(path)?).map_err(invalid)?;
        let manager = read_ifo(&mut udf, "VIDEO_TS.IFO")?;
        let count = VideoManager::parse(&manager)
            .map_err(invalid)?
            .title_set_count();
        let mut sets = Vec::new();
        let mut total = manager.len();
        for n in 1..=count {
            let bytes = read_ifo(&mut udf, &format!("VTS_{n:02}_0.IFO"))?;
            total += bytes.len();
            if total > 32 * 1024 * 1024 {
                return Err("menu IFO cache exceeds 32 MiB".into());
            }
            TitleSet::parse(&bytes).map_err(invalid)?;
            sets.push(bytes);
        }
        Ok(Self {
            manager,
            sets,
            machine: Machine::default(),
            stopped: false,
            position: Position {
                domain: Domain::Manager,
                pgc: 1,
                first_cell: 1,
                title: 1,
                chapter: 1,
            },
            resume: None,
            resume_tick: None,
        })
    }
    fn manager(&self) -> Result<VideoManager<'_>> {
        VideoManager::parse(&self.manager).map_err(|e| invalid(e).into())
    }
    fn set(&self, n: u8) -> Result<TitleSet<'_>> {
        TitleSet::parse(
            self.sets
                .get(usize::from(n.checked_sub(1).ok_or("zero title set")?))
                .ok_or("missing title set")?,
        )
        .map_err(|e| invalid(e).into())
    }
    fn pgc(&self) -> Result<ProgramChain<'_>> {
        let p = self.position;
        match p.domain {
            Domain::Manager => self
                .manager()?
                .menus()
                .map_err(invalid)?
                .ok_or("no manager menus")?
                .preferred(*b"en")
                .map_err(invalid)?
                .pgc(p.pgc)
                .map_err(|e| invalid(e).into()),
            Domain::Menu(n) => self
                .set(n)?
                .menus()
                .map_err(invalid)?
                .ok_or("no title-set menus")?
                .preferred(*b"en")
                .map_err(invalid)?
                .pgc(p.pgc)
                .map_err(|e| invalid(e).into()),
            Domain::Title(n) => self.set(n)?.pgc(p.pgc).map_err(|e| invalid(e).into()),
        }
    }
    fn commands(&mut self, kind: usize) -> Result<Action> {
        let commands = self
            .pgc()?
            .commands(kind)
            .map_err(invalid)?
            .as_slice()
            .to_vec();
        self.run(&commands)
    }
    fn run(&mut self, commands: &[[u8; 8]]) -> Result<Action> {
        let action = self.machine.run(commands).map_err(|e| {
            io::Error::other(format!(
                "DVD VM {e:?} at {:?}, commands={commands:02x?}",
                self.position
            ))
        })?;
        eprintln!("dvd vm position={:?} action={action:?}", self.position);
        Ok(action)
    }
    pub fn start(&mut self) -> Result<Option<Route>> {
        let first = self.manager()?.first_play().map_err(invalid)?;
        let commands = first
            .map(|p| p.commands(0).map(|c| c.as_slice().to_vec()))
            .transpose()
            .map_err(invalid)?
            .unwrap_or_default();
        let action = self.run(&commands)?;
        if action == Action::Continue {
            self.enter_menu(Domain::Manager, 2)?;
        }
        self.follow(action, true)
    }
    fn enter_menu(&mut self, domain: Domain, kind: u8) -> Result<()> {
        let menus = match domain {
            Domain::Manager => self.manager()?.menus().map_err(invalid)?,
            Domain::Menu(n) => self.set(n)?.menus().map_err(invalid)?,
            Domain::Title(_) => return Err("title is not a menu domain".into()),
        }
        .ok_or("menu domain absent")?;
        let pgc = menus
            .preferred(*b"en")
            .map_err(invalid)?
            .entry(kind)
            .map_err(invalid)?;
        self.position.domain = domain;
        self.position.pgc = pgc;
        self.position.first_cell = 1;
        Ok(())
    }
    fn title(&mut self, local: bool, number: u8, chapter: u16) -> Result<()> {
        let manager = self.manager()?;
        let disc = if local {
            let set = match self.position.domain {
                Domain::Menu(n) | Domain::Title(n) => n,
                Domain::Manager => return Err("local title jump from VMG".into()),
            };
            (1..=manager.title_count())
                .find(|&n| {
                    manager
                        .title(n)
                        .is_ok_and(|t| t.title_set == set && t.title_in_set == number)
                })
                .ok_or("local title absent")?
        } else {
            u16::from(number)
        };
        let title = manager.title(disc).map_err(invalid)?;
        if title.angles != 1 {
            return Err("menu route does not support multiple angles".into());
        }
        let set = self.set(title.title_set)?;
        let entry = set
            .chapter(u16::from(title.title_in_set), chapter)
            .map_err(invalid)?;
        let cell = set
            .pgc(entry.pgc)
            .map_err(invalid)?
            .program_cell(entry.program)
            .map_err(invalid)?;
        self.machine.system[4] = disc;
        self.machine.system[5] = u16::from(title.title_in_set);
        self.machine.system[6] = entry.pgc;
        self.machine.system[7] = chapter;
        self.position = Position {
            domain: Domain::Title(title.title_set),
            pgc: entry.pgc,
            first_cell: cell,
            title: disc,
            chapter,
        };
        Ok(())
    }
    #[allow(clippy::too_many_lines)]
    fn follow(&mut self, mut action: Action, mut pre: bool) -> Result<Option<Route>> {
        for _ in 0..128 {
            match action {
                Action::Exit => {
                    self.stopped = true;
                    return Ok(None);
                }
                Action::Continue | Action::Break => {}
                Action::Goto(_) => return Err("button Goto outside command table".into()),
                Action::Title {
                    local,
                    title,
                    chapter,
                } => {
                    self.title(local, title, chapter)?;
                    pre = true;
                }
                Action::System {
                    call,
                    space,
                    set,
                    title: _,
                    menu,
                    pgc,
                    resume_cell,
                } => {
                    if call {
                        if !matches!(self.position.domain, Domain::Title(_)) {
                            return Err("CallSS outside title".into());
                        }
                        let mut saved = self.position;
                        if resume_cell != 0 {
                            saved.first_cell = resume_cell;
                        }
                        self.resume = Some((saved, 0));
                    }
                    match space {
                        0 => return Err("Jump/Call first-play after startup is unsupported".into()),
                        1 => self.enter_menu(Domain::Manager, menu)?,
                        2 => {
                            let set = if call {
                                match self.position.domain {
                                    Domain::Title(n) => n,
                                    _ => return Err("CallSS outside title".into()),
                                }
                            } else {
                                set
                            };
                            self.enter_menu(Domain::Menu(set), menu)?;
                        }
                        3 => {
                            self.position.domain = Domain::Manager;
                            self.position.pgc = pgc;
                            self.position.first_cell = 1;
                        }
                        _ => return Err("unknown system domain".into()),
                    }
                    pre = true;
                }
                Action::Link {
                    kind,
                    value,
                    button,
                } => {
                    if button != 0 {
                        self.machine.system[8] = u16::from(button) << 10;
                    }
                    match (kind, value) {
                        (4, n) => {
                            self.position.pgc = n;
                            self.position.first_cell = 1;
                            pre = true;
                        }
                        (5, n) => {
                            self.title(true, u8::try_from(self.machine.system[5])?, n)?;
                            pre = false;
                        }
                        (6, n) => {
                            self.position.first_cell =
                                self.pgc()?.program_cell(n).map_err(invalid)?;
                            pre = false;
                        }
                        (7, n) => {
                            self.position.first_cell = u8::try_from(n)?;
                            pre = false;
                        }
                        (1, 0) => {}
                        (1, 9) => {
                            self.position.first_cell = 1;
                            pre = true;
                        }
                        (1, 10..=12) => {
                            let next = self.pgc()?.links()[usize::from(value - 10)];
                            if next == 0 {
                                return Err("missing PGC link".into());
                            }
                            self.position.pgc = next;
                            self.position.first_cell = 1;
                            pre = true;
                        }
                        (1, 13) => {
                            action = self.commands(1)?;
                            pre = false;
                            continue;
                        }
                        (1, 16) => {
                            let (position, tick) = self.resume.ok_or("no title resume position")?;
                            self.position = position;
                            self.resume_tick = Some(tick);
                            pre = false;
                        }
                        _ => return Err(format!("unsupported DVD link {kind}:{value}").into()),
                    }
                }
            }
            if pre {
                action = self.commands(0)?;
                pre = false;
                if action != Action::Continue {
                    continue;
                }
            }
            if self.pgc()?.cell_count() == 0 {
                action = self.commands(1)?;
                if action == Action::Continue {
                    return Err("command-only PGC has no destination".into());
                }
                continue;
            }
            return Ok(Some(self.route()?));
        }
        Err("DVD navigation transition budget exceeded".into())
    }
    fn route(&self) -> Result<Route> {
        let pgc = self.pgc()?;
        if pgc.playback_mode() != 0 {
            return Err("random/shuffle PGC unsupported".into());
        }
        let p = self.position;
        let menu = !matches!(p.domain, Domain::Title(_));
        let video = match p.domain {
            Domain::Manager => self.manager()?.menu_video(),
            Domain::Menu(n) | Domain::Title(n) => self.set(n)?.video(menu),
        }
        .map_err(invalid)?;
        let audio_number = if menu { 1 } else { self.machine.system[1] + 1 };
        let audio = if !menu && self.machine.system[1] == 15 {
            None
        } else {
            match p.domain {
                Domain::Manager => self.manager()?.menu_audio(pgc, audio_number),
                Domain::Menu(n) | Domain::Title(n) => self.set(n)?.audio(menu, pgc, audio_number),
            }
            .map_err(invalid)?
        };
        let mut cells = Vec::new();
        for n in p.first_cell..=pgc.cell_count() {
            let cell = pgc.cell(u16::from(n)).map_err(invalid)?;
            if n != p.first_cell && cell.category & 0x0200 != 0 {
                break;
            }
            if cell.category & 0xf5bf != 0 {
                return Err("angle/interleave cell unsupported".into());
            }
            cells.push(cell);
            // A cell command or still is a navigation boundary.
            if cell.command != 0 || cell.still_seconds != 0 {
                break;
            }
        }
        if cells.is_empty() {
            return Err("invalid start cell".into());
        }
        let subpicture = pgc
            .subpicture(
                if menu {
                    0
                } else {
                    (self.machine.system[2] & 31) as u8
                },
                video.aspect,
            )
            .map_err(invalid)?;
        if (menu || subpicture.is_some())
            && (video.width != 720 || !matches!(video.height, 480 | 576))
        {
            return Err("menu/subpicture presentation requires 720x480 or 720x576".into());
        }
        eprintln!(
            "dvd route {p:?} aspect={:?} audio={audio:?} spu={subpicture:?}",
            video.aspect
        );
        Ok(Route {
            position: p,
            cells,
            video,
            audio,
            subpicture,
            palette: pgc.palette(),
            prohibited: pgc.prohibited_operations(),
        })
    }
    pub fn activate(&mut self, command: [u8; 8]) -> Result<Option<Route>> {
        self.resume_tick = None;
        let action = self.run(&[command])?;
        if action == Action::Continue {
            return Ok(None);
        }
        self.follow(action, false)
    }
    pub fn still(&self, route: &Route) -> Result<u8> {
        let cell = route.cells.last().ok_or("empty route")?;
        if cell.still_seconds != 0 {
            return Ok(cell.still_seconds);
        }
        if usize::from(route.position.first_cell) + route.cells.len() - 1
            == usize::from(self.pgc()?.cell_count())
        {
            Ok(self.pgc()?.still_seconds())
        } else {
            Ok(0)
        }
    }
    pub fn end(&mut self, route: &Route) -> Result<Option<Route>> {
        let last = route.cells.last().ok_or("empty route")?;
        if last.command != 0 {
            let command = *self
                .pgc()?
                .commands(2)
                .map_err(invalid)?
                .as_slice()
                .get(usize::from(last.command - 1))
                .ok_or("invalid cell command")?;
            let action = self.run(&[command])?;
            if action != Action::Continue {
                return self.follow(action, false);
            }
        }
        let next = usize::from(route.position.first_cell) + route.cells.len();
        if next <= usize::from(self.pgc()?.cell_count()) {
            self.position.first_cell = u8::try_from(next)?;
            return Ok(Some(self.route()?));
        }
        let action = self.commands(1)?;
        if action == Action::Continue {
            let next = self.pgc()?.links()[0];
            if next == 0 {
                return Ok(None);
            }
            self.position.pgc = next;
            self.position.first_cell = 1;
            return self.follow(Action::Continue, true);
        }
        self.follow(action, false)
    }
    pub fn menu(&mut self, tick: u64) -> Result<Option<Route>> {
        if let Domain::Title(set) = self.position.domain {
            self.resume = Some((self.position, tick));
            self.enter_menu(Domain::Menu(set), 3)?;
            self.resume_tick = None;
            self.follow(Action::Continue, true)
        } else {
            self.enter_menu(
                self.position.domain,
                if self.position.domain == Domain::Manager {
                    2
                } else {
                    3
                },
            )?;
            self.follow(Action::Continue, true)
        }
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
            .render(output.first.unwrap(), (720, 480), &root.palette, false)
            .unwrap()
            .unwrap();
        assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        let audio = nav.activate(h.button(3).unwrap().command).unwrap().unwrap();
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
