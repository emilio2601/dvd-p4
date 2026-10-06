//! Shared metadata-backed DVD navigation. Sources: `docs/DVD_MENUS.md`.
//! The platform supplies IFO storage, allocation policy, input, and clocks.
use dvd_p4_dvd_ifo::{AudioStream, Cell, ProgramChain, TitleSet, VideoAttributes, VideoManager};
use dvd_p4_dvd_menu::vm::{Action, Machine};
use std::{error::Error, io};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn invalid(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{e:?}"))
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Domain {
    Manager,
    Menu(u8),
    Title(u8),
}
#[derive(Clone, Copy, Debug)]
pub struct Position {
    pub domain: Domain,
    pub pgc: u16,
    pub first_cell: u8,
    pub title: u16,
    pub chapter: u16,
}
#[derive(Clone, Debug)]
pub struct Route {
    pub position: Position,
    pub cells: Vec<Cell>,
    pub video: VideoAttributes,
    pub audio: Option<AudioStream>,
    pub subpicture: Option<u8>,
    pub subtitles_enabled: bool,
    pub subtitle_label: String,
    pub palette: [u32; 16],
    pub prohibited: u32,
}

pub struct Navigator<B> {
    manager: B,
    sets: Vec<B>,
    pub machine: Machine,
    pub stopped: bool,
    pub position: Position,
    resume: Option<(Position, u64)>,
    pub resume_tick: Option<u64>,
}
impl<B: AsRef<[u8]>> Navigator<B> {
    /// Builds navigation state from platform-owned IFO storage.
    /// # Errors
    /// Rejects malformed metadata, missing title sets, and excess retained bytes.
    pub fn from_metadata(manager: B, sets: Vec<B>, max_bytes: usize) -> Result<Self> {
        let count = VideoManager::parse(manager.as_ref())
            .map_err(invalid)?
            .title_set_count();
        if usize::from(count) != sets.len() {
            return Err("title-set metadata count mismatch".into());
        }
        let total = sets.iter().try_fold(manager.as_ref().len(), |total, set| {
            total
                .checked_add(set.as_ref().len())
                .ok_or("menu IFO size overflow")
        })?;
        if max_bytes > 32 * 1024 * 1024 || total > max_bytes {
            return Err("menu IFO cache exceeds platform limit".into());
        }
        for set in &sets {
            TitleSet::parse(set.as_ref()).map_err(invalid)?;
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
    #[must_use]
    pub const fn resume_point(&self) -> Option<(Position, u64)> {
        self.resume
    }

    /// Reads the retained manager metadata.
    /// # Errors
    /// Rejects malformed manager metadata.
    pub fn manager(&self) -> Result<VideoManager<'_>> {
        VideoManager::parse(self.manager.as_ref()).map_err(|e| invalid(e).into())
    }
    fn set(&self, n: u8) -> Result<TitleSet<'_>> {
        TitleSet::parse(
            self.sets
                .get(usize::from(n.checked_sub(1).ok_or("zero title set")?))
                .ok_or("missing title set")?
                .as_ref(),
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
        Ok(action)
    }
    /// Executes first-play commands and resolves the initial route.
    /// # Errors
    /// Rejects unsupported commands, invalid routes, or transition-budget exhaustion.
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
    /// Selects a global or current-title-set title and chapter.
    /// # Errors
    /// Rejects missing title references and unsupported chapter routes.
    pub fn title(&mut self, local: bool, number: u8, chapter: u16) -> Result<()> {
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
        if disc > manager.title_count() {
            let count = manager.title_count();
            let suffix = if count == 1 { "" } else { "s" };
            return Err(
                format!("title {disc} does not exist; disc has {count} title{suffix}").into(),
            );
        }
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
    /// Returns the chapter count for the current title.
    /// # Errors
    /// Rejects a position outside a title or invalid title metadata.
    pub fn chapter_count(&self) -> Result<u16> {
        let Domain::Title(set) = self.position.domain else {
            return Err("current position is not a title".into());
        };
        let title = self
            .manager()?
            .title(self.position.title)
            .map_err(invalid)?;
        self.set(set)?
            .chapter_count(u16::from(title.title_in_set))
            .map_err(|e| invalid(e).into())
    }
    #[allow(clippy::too_many_lines)]
    /// Resolves VM actions and optional pre-commands to a playable route.
    /// # Errors
    /// Rejects invalid transitions, unsupported commands, and more than 128 transitions.
    pub fn follow(&mut self, mut action: Action, mut pre: bool) -> Result<Option<Route>> {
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
    /// Reads the current route without executing commands.
    /// # Errors
    /// Rejects unsupported cells, stream selections, and presentation formats.
    pub fn route(&self) -> Result<Route> {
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
        let selected = self.machine.system[2] & 63;
        let subtitles_enabled = menu || self.machine.system[2] & 64 != 0;
        let subpicture = if menu {
            pgc.subpicture(0, video.aspect).map_err(invalid)?
        } else if selected == 62 {
            None
        } else if selected >= 32 {
            return Err("unsupported special subtitle stream selection".into());
        } else {
            pgc.subpicture(u8::try_from(selected)?, video.aspect)
                .map_err(invalid)?
        };
        let subtitle_label = if menu {
            String::new()
        } else if subpicture.is_none() {
            "Subtitles: none".into()
        } else {
            let Domain::Title(set) = p.domain else {
                unreachable!()
            };
            let track = self
                .set(set)?
                .subtitle(u8::try_from(selected)?)
                .map_err(invalid)?;
            let language = track.language.map_or_else(
                || "UND".into(),
                |code| String::from_utf8_lossy(&code).to_uppercase(),
            );
            format!(
                "Subtitles: {} {}{}",
                selected + 1,
                language,
                if subtitles_enabled {
                    ""
                } else {
                    " (off; forced only)"
                }
            )
        };
        if (menu || subpicture.is_some())
            && (video.width != 720 || !matches!(video.height, 480 | 576))
        {
            return Err("menu/subpicture presentation requires 720x480 or 720x576".into());
        }
        Ok(Route {
            position: p,
            cells,
            video,
            audio,
            subpicture,
            subtitles_enabled,
            subtitle_label,
            palette: pgc.palette(),
            prohibited: pgc.prohibited_operations(),
        })
    }
    /// Executes an authored button command.
    /// # Errors
    /// Rejects unsupported commands and invalid resulting routes.
    pub fn activate(&mut self, command: [u8; 8]) -> Result<Option<Route>> {
        self.resume_tick = None;
        let action = self.run(&[command])?;
        if action == Action::Continue {
            return Ok(None);
        }
        self.follow(action, false)
    }
    /// Cycle available title tracks, or toggle normal subtitle display.
    /// # Errors
    /// Rejects invalid subtitle mappings or navigation routes.
    pub fn subtitles(&mut self, toggle: bool, tick: u64) -> Result<Option<Route>> {
        let Domain::Title(set) = self.position.domain else {
            return Ok(None);
        };
        let vts = self.set(set)?;
        let pgc = self.pgc()?;
        let aspect = vts.video(false).map_err(invalid)?.aspect;
        let mut tracks = Vec::new();
        for n in 0..vts.subtitle_count().map_err(invalid)? {
            if pgc.subpicture(n, aspect).map_err(invalid)?.is_some() {
                vts.subtitle(n).map_err(invalid)?;
                tracks.push(u16::from(n));
            }
        }
        if tracks.is_empty() {
            return Ok(None);
        }
        let old = self.machine.system[2];
        let selected = old & 63;
        let next = if toggle {
            if tracks.contains(&selected) {
                old ^ 64
            } else {
                tracks[0] | 64
            }
        } else if old & 64 == 0 {
            tracks[0] | 64
        } else if let Some(n) = tracks.iter().copied().find(|&n| n > selected) {
            n | 64
        } else {
            selected
        };
        self.machine.system[2] = next;
        let route = match self.route() {
            Ok(route) => route,
            Err(e) => {
                self.machine.system[2] = old;
                return Err(e);
            }
        };
        self.resume_tick = Some(tick);
        Ok(Some(route))
    }
    /// Reads the still duration for the active cell or PGC.
    /// # Errors
    /// Rejects invalid cell or PGC references.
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
    /// Executes cell and PGC completion behavior.
    /// # Errors
    /// Rejects invalid commands, references, and unsupported transitions.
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
    /// Calls the root menu and retains the title resume position.
    /// # Errors
    /// Rejects invalid menu references or unsupported navigation commands.
    pub fn menu(&mut self, tick: u64) -> Result<Option<Route>> {
        if let Domain::Title(set) = self.position.domain {
            if self.set(set)?.menus().map_err(invalid)?.is_none() {
                return Ok(None);
            }
            let resume = (self.position, tick);
            self.enter_menu(Domain::Menu(set), 3)?;
            self.resume = Some(resume);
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
    /// Reports whether the current title set has a menu domain for a root-menu call.
    /// # Errors
    /// Rejects invalid title-set metadata.
    pub fn root_menu_available(&self) -> Result<bool> {
        match self.position.domain {
            Domain::Title(set) => Ok(self.set(set)?.menus().map_err(invalid)?.is_some()),
            Domain::Manager | Domain::Menu(_) => Ok(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn title_set_fixture() -> Vec<u8> {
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
        bytes
    }

    #[test]
    fn platform_buffers_are_borrowed_and_metadata_budget_is_enforced() {
        let mut manager = vec![0; 4096];
        manager[..12].copy_from_slice(b"DVDVIDEO-VMG");
        for (at, value) in [(28, 1u32), (128, 511), (196, 1), (2052, 19)] {
            manager[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        manager[62..64].copy_from_slice(&1u16.to_be_bytes());
        manager[2048..2050].copy_from_slice(&1u16.to_be_bytes());
        manager[2056..2068].copy_from_slice(&[0, 1, 0, 1, 0, 0, 1, 1, 0, 0, 0, 0]);
        let set = title_set_fixture();
        let total = manager.len() + set.len();
        assert!(
            Navigator::from_metadata(manager.as_slice(), vec![set.as_slice()], total - 1).is_err()
        );
        assert!(Navigator::from_metadata(manager.as_slice(), Vec::new(), total).is_err());
        let mut nav =
            Navigator::from_metadata(manager.as_slice(), vec![set.as_slice()], total).unwrap();
        assert_eq!(nav.manager.as_ptr(), manager.as_ptr());
        assert_eq!(nav.sets[0].as_ptr(), set.as_ptr());
        nav.title(false, 1, 1).unwrap();
        assert_eq!(nav.position.domain, Domain::Title(1));
        assert!(nav.menu(720_000).unwrap().is_none());
    }

    #[test]
    fn absent_menu_preserves_title_and_resume_state() {
        let bytes = title_set_fixture();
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
}
