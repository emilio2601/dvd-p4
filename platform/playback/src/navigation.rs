//! Shared metadata-backed DVD navigation. Sources: `docs/DVD_NAVIGATION.md`.
//! The platform supplies IFO storage, allocation policy, input, and clocks.
use dvd_p4_dvd_ifo::{AudioStream, Cell, ProgramChain, TitleSet, VideoAttributes, VideoManager};
use dvd_p4_dvd_menu::vm::{Action, Machine};
use std::{error::Error, io};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn invalid(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{e:?}"))
}
// DVDInfo SPRM 20 uses enabled bits. IFO VMG category uses prohibited bits.
fn select_region(prohibited: u8, drive_enabled: Option<u8>, preferred: u8) -> Result<u8> {
    let allowed = !prohibited & drive_enabled.unwrap_or(u8::MAX);
    if allowed == 0 {
        return Err("DVD region failure: disc and player have no permitted region".into());
    }
    let preferred = allowed & preferred;
    let selected = if preferred == 0 { allowed } else { preferred };
    Ok(1 << selected.trailing_zeros())
}

fn angle_cell(pgc: ProgramChain<'_>, first: u16, angle: u16) -> Result<(u16, u16)> {
    let block = pgc.cell(first).map_err(invalid)?.category & 0xf000;
    if block == 0 {
        return Ok((first, first + 1));
    }
    if block != 0x5000 {
        return Err("invalid angle block start".into());
    }
    for offset in 1..=8_u16 {
        let n = first + offset;
        if n > u16::from(pgc.cell_count()) {
            break;
        }
        match pgc.cell(n).map_err(invalid)?.category & 0xf000 {
            0x9000 => (),
            0xd000 => {
                if angle == 0 || angle > offset + 1 {
                    return Err("selected angle is absent from cell block".into());
                }
                return Ok((first + angle - 1, n + 1));
            }
            _ => return Err("invalid angle block sequence".into()),
        }
    }
    Err("angle block has no end within nine angles".into())
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Domain {
    Manager,
    Menu(u8),
    Title(u8),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Position {
    pub domain: Domain,
    pub pgc: u16,
    pub first_cell: u8,
    pub title: u16,
    pub chapter: u16,
}
/// A valid DVD operation outside the supported navigation subset.
#[derive(Debug)]
pub struct UnsupportedNavigation {
    pub feature: &'static str,
    pub position: Position,
    pub line: Option<usize>,
}
impl std::fmt::Display for UnsupportedNavigation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unsupported DVD {} at {:?}", self.feature, self.position)?;
        if let Some(line) = self.line {
            write!(f, ", command {line}")?;
        }
        Ok(())
    }
}
impl Error for UnsupportedNavigation {}

#[derive(Debug)]
struct MissingTitleSet(u8);
impl std::fmt::Display for MissingTitleSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "title-set {} metadata is not loaded", self.0)
    }
}
impl Error for MissingTitleSet {}

#[derive(Clone, Debug)]
pub struct Route {
    pub position: Position,
    pub cells: Vec<Cell>,
    /// First physical PGC cell after the selected route, including skipped angles.
    pub next_cell: u16,
    /// Sector origins of chapters in this PGC, for output labels.
    pub chapter_sectors: Vec<(u32, u16)>,
    /// User chapter limit ends this route before authored completion commands.
    pub stop_after: bool,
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
    sets: Vec<Option<B>>,
    retained: usize,
    max_bytes: usize,
    pub machine: Machine,
    pub stopped: bool,
    pub position: Position,
    resume: Option<(Position, u64)>,
    pub resume_tick: Option<u64>,
}
impl<B: AsRef<[u8]>> Navigator<B> {
    fn unsupported(&self, feature: &'static str) -> Box<dyn Error> {
        Box::new(UnsupportedNavigation {
            feature,
            position: self.position,
            line: None,
        })
    }
    fn transaction<T>(&mut self, operation: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.with_navigation_state(true, operation)
    }

    fn with_navigation_state<T>(
        &mut self,
        commit: bool,
        operation: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let saved = (
            self.machine.clone(),
            self.position,
            self.resume,
            self.resume_tick,
            self.stopped,
        );
        let result = operation(self);
        if !commit || result.is_err() {
            (
                self.machine,
                self.position,
                self.resume,
                self.resume_tick,
                self.stopped,
            ) = saved;
        }
        result
    }

    /// Previews navigation without changing VM, random, position or resume state.
    /// Loaded metadata remains cached. Use with `resolve` to load missing IFOs.
    /// The operation must not perform external input or output.
    /// # Errors
    /// Returns the operation error with navigation state restored.
    pub fn preview<T>(&mut self, operation: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.with_navigation_state(false, operation)
    }

    /// Builds navigation state from platform-owned IFO storage.
    /// # Errors
    /// Rejects malformed metadata, missing title sets, and excess retained bytes.
    pub fn from_metadata(manager: B, sets: Vec<B>, max_bytes: usize) -> Result<Self> {
        let mut navigation = Self::from_manager(manager, max_bytes)?;
        if navigation.sets.len() != sets.len() {
            return Err("title-set metadata count mismatch".into());
        }
        for (index, bytes) in sets.into_iter().enumerate() {
            navigation.insert_set(index, bytes)?;
        }
        Ok(navigation)
    }

    /// Starts with manager metadata only. Use `resolve` for navigation operations
    /// that can enter a title set. The platform loads each set on its first use.
    /// # Errors
    /// Rejects malformed manager metadata or an exceeded metadata budget.
    pub fn from_manager(manager: B, max_bytes: usize) -> Result<Self> {
        let count = VideoManager::parse(manager.as_ref())
            .map_err(invalid)?
            .title_set_count();
        u8::try_from(count).map_err(|_| "too many title sets")?;
        let retained = manager.as_ref().len();
        if max_bytes > 32 * 1024 * 1024 || retained > max_bytes {
            return Err("menu IFO cache exceeds platform limit".into());
        }
        let sets = (0..count).map(|_| None).collect();
        let mut machine = Machine::default();
        machine.system[20] = u16::from(select_region(
            VideoManager::parse(manager.as_ref())
                .map_err(invalid)?
                .prohibited_regions(),
            None,
            1,
        )?);
        Ok(Self {
            manager,
            sets,
            retained,
            max_bytes,
            machine,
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
    fn insert_set(&mut self, index: usize, bytes: B) -> Result<()> {
        TitleSet::parse(bytes.as_ref()).map_err(invalid)?;
        let retained = self
            .retained
            .checked_add(bytes.as_ref().len())
            .ok_or("menu IFO size overflow")?;
        if retained > self.max_bytes {
            return Err("menu IFO cache exceeds platform limit".into());
        }
        self.sets[index] = Some(bytes);
        self.retained = retained;
        Ok(())
    }

    /// Resolves a navigation operation, loading missing title sets through the
    /// platform. On a missing set, restore VM/register/resume state before retry.
    /// The operation must not perform external side effects: it can run again.
    /// Successfully loaded metadata stays available for later operations.
    /// # Errors
    /// Returns navigation, loader, metadata validation, or budget errors. Failed
    /// operations leave navigation state unchanged.
    pub fn resolve<T>(
        &mut self,
        mut operation: impl FnMut(&mut Self) -> Result<T>,
        mut load: impl FnMut(u8) -> Result<B>,
    ) -> Result<T> {
        loop {
            match self.transaction(&mut operation) {
                Err(error) => {
                    let set = error.downcast::<MissingTitleSet>()?.0;
                    let bytes = load(set)?;
                    self.insert_set(usize::from(set - 1), bytes)?;
                }
                result => return result,
            }
        }
    }

    #[must_use]
    pub const fn resume_point(&self) -> Option<(Position, u64)> {
        self.resume
    }

    /// Sets one permitted software-player region before first-play.
    /// The platform supplies the region selected from read-only drive status.
    /// # Errors
    /// Rejects an empty region mask or a region prohibited by the disc.
    pub fn set_player_region(&mut self, enabled: u8) -> Result<()> {
        let allowed = !self.manager()?.prohibited_regions() & enabled;
        if allowed == 0 {
            return Err("DVD region failure: drive and disc regions do not match".into());
        }
        self.machine.system[20] = u16::from(select_region(
            self.manager()?.prohibited_regions(),
            Some(enabled),
            u8::try_from(self.machine.system[20]).unwrap_or(0),
        )?);
        Ok(())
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
                .ok_or("title set outside manager range")?
                .as_ref()
                .ok_or(MissingTitleSet(n))?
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
        let action = self
            .machine
            .run_reported(commands)
            .map_err(|failure| -> Box<dyn Error> {
                if failure.error == dvd_p4_dvd_menu::Error::Unsupported {
                    let c = commands[failure.line - 1];
                    let feature = match (c[0] >> 5, c[0] & 15, c[1] & 15) {
                        (2, 1, _) => "angle selection (SetSTN)",
                        _ => "VM command",
                    };
                    return Box::new(UnsupportedNavigation {
                        feature,
                        position: self.position,
                        line: Some(failure.line),
                    });
                }
                io::Error::other(format!(
                    "DVD VM {:?} at {:?}, command {}",
                    failure.error, self.position, failure.line
                ))
                .into()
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
        if !(1..=9).contains(&self.machine.system[3]) {
            return Err("invalid angle selection".into());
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
    /// Sets the resume origin to a selected physical cell in the current title.
    /// Does not execute commands. Call only for a cell in the active route.
    /// # Errors
    /// Rejects a sector that is not a selected cell origin in this PGC.
    pub fn position_at_sector(&mut self, sector: u32) -> Result<()> {
        if !matches!(self.position.domain, Domain::Title(_)) {
            return Err("clock segment outside title".into());
        }
        let pgc = self.pgc()?;
        let mut n = 1;
        let mut found = None;
        while n <= u16::from(pgc.cell_count()) {
            let (selected, next) = angle_cell(pgc, n, self.machine.system[3])?;
            if pgc.cell(selected).map_err(invalid)?.first_sector.0 == sector {
                found = Some(n);
                break;
            }
            n = next;
        }
        let first_cell = u8::try_from(found.ok_or("clock segment cell absent")?)?;
        let chapter = self
            .chapter_sectors()?
            .into_iter()
            .filter(|(at, _)| *at <= sector)
            .max_by_key(|(at, _)| *at)
            .map_or(self.position.chapter, |(_, chapter)| chapter);
        self.position.first_cell = first_cell;
        self.position.chapter = chapter;
        self.machine.system[7] = chapter;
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

    /// Restricts a resolved title route to an inclusive user chapter limit.
    /// Authored commands remain active inside the range. The user limit takes
    /// precedence over commands at the boundary and does not enter another title.
    /// # Errors
    /// Rejects a menu route, an absent chapter, or a route beyond the limit.
    pub fn through_chapter(&self, mut route: Route, end: u16) -> Result<Route> {
        let Domain::Title(set) = route.position.domain else {
            return Err("chapter limit requires a resolved title route".into());
        };
        let title = self
            .manager()?
            .title(route.position.title)
            .map_err(invalid)?;
        let vts = self.set(set)?;
        let count = vts
            .chapter_count(u16::from(title.title_in_set))
            .map_err(invalid)?;
        if end == 0 || end > count || route.position.chapter > end {
            return Err("chapter limit is outside the resolved title".into());
        }
        let last = vts
            .chapter(u16::from(title.title_in_set), end)
            .map_err(invalid)?;
        let pgc = vts.pgc(route.position.pgc).map_err(invalid)?;
        let boundary = if end < count {
            let next = vts
                .chapter(u16::from(title.title_in_set), end + 1)
                .map_err(invalid)?;
            (next.pgc == route.position.pgc)
                .then(|| pgc.program_cell(next.program))
                .transpose()
                .map_err(invalid)?
        } else {
            None
        };
        if let Some(boundary) = boundary {
            if u16::from(boundary) <= route.next_cell {
                let (selected, _) = angle_cell(pgc, u16::from(boundary), self.machine.system[3])?;
                let sector = pgc.cell(selected).map_err(invalid)?.first_sector.0;
                route.cells.retain(|cell| cell.first_sector.0 < sector);
                route.next_cell = u16::from(boundary);
                route.stop_after = true;
            }
        } else if last.pgc == route.position.pgc && route.next_cell > u16::from(pgc.cell_count()) {
            route.stop_after = true;
        }
        if route.cells.is_empty() {
            return Err("chapter limit contains no selected cells".into());
        }
        Ok(route)
    }

    fn chapter_sectors(&self) -> Result<Vec<(u32, u16)>> {
        let Domain::Title(set) = self.position.domain else {
            return Ok(Vec::new());
        };
        let title = self
            .manager()?
            .title(self.position.title)
            .map_err(invalid)?;
        let vts = self.set(set)?;
        let mut result = Vec::new();
        for chapter in 1..=self.chapter_count()? {
            let entry = vts
                .chapter(u16::from(title.title_in_set), chapter)
                .map_err(invalid)?;
            if entry.pgc == self.position.pgc {
                let pgc = vts.pgc(entry.pgc).map_err(invalid)?;
                let cell = pgc.program_cell(entry.program).map_err(invalid)?;
                let (selected, _) = angle_cell(pgc, u16::from(cell), self.machine.system[3])?;
                result.push((pgc.cell(selected).map_err(invalid)?.first_sector.0, chapter));
            }
        }
        Ok(result)
    }
    fn relative_program(&mut self, next: bool) -> Result<()> {
        let pgc = self.pgc()?;
        let mut program = 0;
        for number in 1..=u16::from(pgc.program_count()) {
            if pgc.program_cell(number).map_err(invalid)? <= self.position.first_cell {
                program = number;
            }
        }
        let target = if next {
            program.checked_add(1)
        } else {
            program.checked_sub(1)
        }
        .ok_or("missing relative program")?;
        self.position.first_cell = pgc.program_cell(target).map_err(invalid)?;
        Ok(())
    }

    fn sync_title_chapter(&mut self) -> Result<()> {
        let Domain::Title(set) = self.position.domain else {
            return Ok(());
        };
        let pgc = self.pgc()?;
        let mut current = None;
        if pgc.cell_count() != 0 {
            let title = self
                .manager()?
                .title(self.position.title)
                .map_err(invalid)?;
            for chapter in 1..=self.chapter_count()? {
                let entry = self
                    .set(set)?
                    .chapter(u16::from(title.title_in_set), chapter)
                    .map_err(invalid)?;
                if entry.pgc == self.position.pgc {
                    let cell = pgc.program_cell(entry.program).map_err(invalid)?;
                    if cell <= self.position.first_cell
                        && current.is_none_or(|(previous, _)| cell >= previous)
                    {
                        current = Some((cell, chapter));
                    }
                }
            }
        }
        self.machine.system[6] = self.position.pgc;
        if let Some((_, chapter)) = current {
            self.position.chapter = chapter;
            self.machine.system[7] = chapter;
        }
        Ok(())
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
                        0 => return Err(self.unsupported("Jump/Call first-play after startup")),
                        1 => self.enter_menu(Domain::Manager, menu)?,
                        2 => {
                            let set = match self.position.domain {
                                Domain::Title(current) if call => current,
                                Domain::Menu(current) if set == 0 => current,
                                _ => set,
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
                        (1, 1) => pre = false, // LinkTopCell: restart without PGC pre-commands.
                        (1, 6 | 7) => {
                            self.relative_program(value == 6)?;
                            pre = false;
                        }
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
                        _ => return Err(self.unsupported("link destination")),
                    }
                }
            }
            self.sync_title_chapter()?;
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
    #[allow(clippy::too_many_lines)]
    pub fn route(&self) -> Result<Route> {
        self.route_inner(false)
    }

    /// Extends a title route across adjacent or selected-angle clock resets. No commands
    /// execute here. The consumer must translate input clocks and preserve
    /// output queues; other consumers keep using `route`.
    /// # Errors
    /// Rejects invalid metadata under the same checks as `route`.
    pub fn continuous_title_route(&self, route: Route) -> Result<Route> {
        if route.stop_after
            || route.position != self.position
            || !matches!(route.position.domain, Domain::Title(_))
            || route
                .audio
                .is_some_and(|audio| audio.codec != dvd_p4_dvd_ifo::AudioCodec::Ac3)
        {
            return Ok(route);
        }
        self.route_inner(true)
    }

    #[allow(clippy::too_many_lines)]
    fn route_inner(&self, continuous: bool) -> Result<Route> {
        if !(1..=9).contains(&self.machine.system[3]) {
            return Err("invalid angle selection".into());
        }
        let pgc = self.pgc()?;
        if pgc.playback_mode() != 0 {
            return Err(self.unsupported("random/shuffle PGC"));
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
        let mut n = u16::from(p.first_cell);
        let mut next_cell = n;
        while n <= u16::from(pgc.cell_count()) {
            let (selected, following) = angle_cell(pgc, n, self.machine.system[3])?;
            let cell = pgc.cell(selected).map_err(invalid)?;
            if n != u16::from(p.first_cell) && cell.category & 0x0200 != 0 {
                let adjacent = cells.last().is_some_and(|previous: &Cell| {
                    previous.last_sector.0.checked_add(1) == Some(cell.first_sector.0)
                });
                // Selected angle cells are consecutive in playback order, but
                // other angles can occupy the sectors between them.
                let angle_boundary = cell.category & 0xf000 != 0
                    || cells
                        .last()
                        .is_some_and(|previous| previous.category & 0xf000 != 0);
                if !continuous || (!adjacent && !angle_boundary) {
                    break;
                }
            }
            // DVDInfo PGC cell category: angle mode/type, interleave, seamless,
            // STC discontinuity and seamless-angle fields. Reserved bits fail.
            if cell.category & 0x00bf != 0 {
                return Err("unsupported cell category".into());
            }
            next_cell = following;
            cells.push(cell);
            // A cell command or still is a navigation boundary.
            if cell.command != 0 || cell.still_seconds != 0 {
                break;
            }
            n = next_cell;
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
            return Err(self.unsupported("special subtitle stream selection"));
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
            next_cell,
            chapter_sectors: self.chapter_sectors()?,
            stop_after: false,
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
        self.transaction(|nav| nav.activate_inner(command))
    }
    fn activate_inner(&mut self, command: [u8; 8]) -> Result<Option<Route>> {
        self.resume_tick = None;
        let angle = self.machine.system[3];
        let action = self.run(&[command])?;
        if matches!(self.position.domain, Domain::Title(_)) && self.machine.system[3] != angle {
            return Err(self.unsupported("live angle change"));
        }
        if action == Action::Continue {
            self.route()?;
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
        if route.stop_after {
            return Ok(0);
        }
        let cell = route.cells.last().ok_or("empty route")?;
        if cell.still_seconds != 0 {
            return Ok(cell.still_seconds);
        }
        if route.next_cell == u16::from(self.pgc()?.cell_count()) + 1 {
            Ok(self.pgc()?.still_seconds())
        } else {
            Ok(0)
        }
    }
    /// Executes cell and PGC completion behavior.
    /// # Errors
    /// Rejects invalid commands, references, and unsupported transitions.
    pub fn end(&mut self, route: &Route) -> Result<Option<Route>> {
        self.transaction(|nav| nav.end_inner(route))
    }
    fn end_inner(&mut self, route: &Route) -> Result<Option<Route>> {
        if route.stop_after {
            return Ok(None);
        }
        let last = route.cells.last().ok_or("empty route")?;
        if last.command != 0 {
            let command = *self
                .pgc()?
                .commands(2)
                .map_err(invalid)?
                .as_slice()
                .get(usize::from(last.command - 1))
                .ok_or("invalid cell command")?;
            let angle = self.machine.system[3];
            let action = self.run(&[command])?;
            if self.machine.system[3] != angle {
                return Err(self.unsupported("live angle change"));
            }
            if action != Action::Continue {
                return self.follow(action, false);
            }
        }
        let next = route.next_cell;
        if next <= u16::from(self.pgc()?.cell_count()) {
            self.position.first_cell = u8::try_from(next)?;
            let pgc = self.pgc()?;
            let (selected, _) = angle_cell(pgc, next, self.machine.system[3])?;
            let sector = pgc.cell(selected).map_err(invalid)?.first_sector.0;
            if let Some((_, chapter)) = self
                .chapter_sectors()?
                .into_iter()
                .filter(|&(at, _)| at <= sector)
                .max_by_key(|&(at, _)| at)
            {
                self.position.chapter = chapter;
                self.machine.system[7] = chapter;
            }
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
        self.transaction(|nav| nav.menu_inner(tick))
    }
    fn menu_inner(&mut self, tick: u64) -> Result<Option<Route>> {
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
    fn manager_fixture(angles: u8, chapters: u16) -> Vec<u8> {
        let mut bytes = vec![0; 4096];
        bytes[..12].copy_from_slice(b"DVDVIDEO-VMG");
        for (at, value) in [(28, 1_u32), (128, 511), (196, 1), (2052, 19)] {
            bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        bytes[62..64].copy_from_slice(&1_u16.to_be_bytes());
        bytes[2048..2050].copy_from_slice(&1_u16.to_be_bytes());
        bytes[2057] = angles;
        bytes[2058..2060].copy_from_slice(&chapters.to_be_bytes());
        bytes[2062] = 1;
        bytes[2063] = 1;
        bytes
    }

    fn command_fixture(kind: usize, commands: &[[u8; 8]]) -> Vec<u8> {
        let mut set = title_set_fixture();
        set[0x200] = 0x40;
        set[4100..4104].copy_from_slice(&1023_u32.to_be_bytes());
        set[4340..4342].copy_from_slice(&400_u16.to_be_bytes());
        let at = 4512;
        set[at + 6..at + 8].copy_from_slice(
            &u16::try_from(8 + commands.len() * 8 - 1)
                .unwrap()
                .to_be_bytes(),
        );
        set[at + kind * 2..at + kind * 2 + 2]
            .copy_from_slice(&u16::try_from(commands.len()).unwrap().to_be_bytes());
        for (index, command) in commands.iter().enumerate() {
            set[at + 8 + index * 8..at + 16 + index * 8].copy_from_slice(command);
        }
        set
    }
    #[test]
    fn rejected_navigation_restores_registers_position_and_resume() {
        // Literal project-owned commands from DVDInfo vmi.html, types 0, 2, 3.
        let set = command_fixture(
            0,
            &[[0x71, 0, 0, 4, 0, 123, 0, 0], [0xe0, 0, 0, 0, 0, 0, 0, 0]],
        );
        let mut nav = Navigator::from_metadata(manager_fixture(1, 1), vec![set], 16384).unwrap();
        nav.title(false, 1, 1).unwrap();
        nav.resume = Some((nav.position, 123));
        nav.resume_tick = Some(456);
        let saved = (
            nav.machine.clone(),
            nav.position,
            nav.resume,
            nav.resume_tick,
        );
        let error = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap_err();
        let error = error.downcast_ref::<UnsupportedNavigation>().unwrap();
        assert_eq!(error.feature, "VM command");
        assert_eq!(error.line, Some(2));
        assert_eq!(nav.machine.general, saved.0.general);
        assert_eq!(nav.machine.system, saved.0.system);
        assert_eq!(
            (nav.position, nav.resume, nav.resume_tick),
            (saved.1, saved.2, saved.3)
        );
        assert!(!nav.stopped);
        assert!(nav.route().is_ok());
        // A mixed SetSTN must not leave an audio change after rejecting a live change.
        assert!(
            nav.activate([0x51, 0, 0, 0x81, 0, 0x82, 0, 0])
                .unwrap_err()
                .is::<UnsupportedNavigation>()
        );
        assert_eq!(nav.machine.system, saved.0.system);
        // A supported command remains usable after the rejection.
        assert!(
            nav.activate([0x71, 0, 0, 5, 0, 42, 0, 0])
                .unwrap()
                .is_none()
        );
        assert_eq!(nav.machine.general[5], 42);
    }
    #[test]
    fn parental_requests_in_pre_and_post_commands_follow_acceptance() {
        for kind in [0, 1] {
            let set = command_fixture(
                kind,
                &[
                    [0, 3, 0, 0, 0, 0, 4, 3],
                    [0x30, 1, 0, 0, 0, 0, 0, 0], // Rejected path exits.
                    [0x61, 0, 0, 5, 0, 0x8d, 0, 0],
                ],
            );
            let mut nav =
                Navigator::from_metadata(manager_fixture(1, 1), vec![set], 16384).unwrap();
            nav.machine.system[13] = 1;
            let route = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap().unwrap();
            assert_eq!(route.position.domain, Domain::Title(1));
            if kind == 1 {
                assert!(nav.end(&route).unwrap().is_none());
            }
            assert_eq!(nav.machine.system[13], 4);
            assert_eq!(nav.machine.general[5], 4);
            assert!(!nav.stopped);
        }
    }

    #[test]
    fn unsupported_completion_is_reported_without_state_damage() {
        let set = command_fixture(1, &[[0xe0, 0, 0, 0, 0, 0, 0, 0]]);
        let mut nav = Navigator::from_metadata(manager_fixture(1, 1), vec![set], 16384).unwrap();
        nav.title(false, 1, 1).unwrap();
        let position = nav.position;
        let route = nav.route().unwrap();
        let error = nav.end(&route).unwrap_err();
        assert!(error.is::<UnsupportedNavigation>());
        assert_eq!(nav.position, position);
        assert!(!nav.stopped);
        // The caller can hold this route and process another user action.
        assert!(
            nav.activate([0x71, 0, 0, 5, 0, 42, 0, 0])
                .unwrap()
                .is_none()
        );
    }

    fn angle_set_fixture() -> Vec<u8> {
        // Literal IFO tables, independent of navigation and sector routing code.
        let mut set = title_set_fixture();
        set[0x200] = 0x40; // MPEG-2, NTSC, 4:3, 720x480.
        for (at, value) in [(2052, 19_u32), (4100, 395)] {
            set[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        set[2064..2068].copy_from_slice(&[0, 1, 0, 2]);
        set[4114] = 2;
        set[4115] = 5;
        set[4346..4348].copy_from_slice(&360_u16.to_be_bytes());
        set[4348..4350].copy_from_slice(&[1, 5]);
        for (index, category, first, last_nav, last, vob) in [
            (0, 0_u16, 0_u32, 0_u32, 9_u32, 1_u16),
            (1, 0x5c00, 10, 24, 25, 2),
            (2, 0x9c00, 14, 22, 23, 3),
            (3, 0xdc00, 16, 16, 19, 4),
            (4, 0x0200, 26, 26, 29, 5),
        ] {
            let at = 4352 + index * 24;
            set[at..at + 24].fill(0);
            set[at..at + 2].copy_from_slice(&category.to_be_bytes());
            for (offset, value) in [(8, first), (16, last_nav), (20, last)] {
                set[at + offset..at + offset + 4].copy_from_slice(&value.to_be_bytes());
            }
            let position = 4472 + index * 4;
            set[position..position + 4].copy_from_slice(&[0, u8::try_from(vob).unwrap(), 0, 1]);
        }
        set
    }
    #[test]
    fn angle_blocks_advance_physical_cells_and_chapter_limit_precedes_commands() {
        let manager = manager_fixture(3, 2);
        let mut set = angle_set_fixture();
        let mut nav = Navigator::from_metadata(manager, vec![set.clone()], 16384).unwrap();
        nav.title(false, 1, 1).unwrap();
        let route = nav.route().unwrap();
        assert_eq!(
            route
                .cells
                .iter()
                .map(|cell| cell.vob_id)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(route.next_cell, 5);
        assert_eq!(route.chapter_sectors, [(0, 1), (26, 2)]);
        assert_eq!(nav.still(&route).unwrap(), 0);
        let bounded = nav.through_chapter(route.clone(), 1).unwrap();
        assert!(bounded.stop_after);
        assert!(nav.end(&bounded).unwrap().is_none());
        assert_eq!(nav.position.first_cell, 1);
        let second = nav.end(&route).unwrap().unwrap();
        assert_eq!(second.position.first_cell, 5);
        assert_eq!(second.position.chapter, 2);
        assert_eq!(nav.machine.system[7], 2);
        assert_eq!(second.next_cell, 6);
        assert!(nav.through_chapter(second.clone(), 1).is_err());
        assert!(nav.through_chapter(second, 2).unwrap().stop_after);
        // A middle cell cannot be the first member of an angle block.
        set[4376..4378].copy_from_slice(&0x9c00_u16.to_be_bytes());
        let mut nav = Navigator::from_metadata(manager_fixture(3, 2), vec![set], 16384).unwrap();
        nav.title(false, 1, 1).unwrap();
        assert!(nav.route().is_err());
    }
    #[test]
    fn selected_angles_keep_chapters_and_completion_on_the_selected_cells() {
        let mut set = angle_set_fixture();
        set[2052..2056].copy_from_slice(&23_u32.to_be_bytes());
        set[2068..2072].copy_from_slice(&[0, 1, 0, 3]);
        set[4114] = 3;
        set[4348..4351].copy_from_slice(&[1, 2, 5]); // Chapter 2 starts in the angle block.
        for (angle, vob, sector) in [(1, 2, 10), (2, 3, 14), (3, 4, 16)] {
            let mut nav =
                Navigator::from_metadata(manager_fixture(3, 3), vec![set.clone()], 16384).unwrap();
            // Menu preference is set before entering the title.
            nav.run(&[[0x51, 0, 0, 0, 0, 0x80 | angle, 0, 0]]).unwrap();
            nav.title(false, 1, 2).unwrap();
            let route = nav.route().unwrap();
            assert_eq!(route.cells.len(), 1);
            assert_eq!(route.cells[0].vob_id, vob);
            assert_eq!(route.chapter_sectors, [(0, 1), (sector, 2), (26, 3)]);
            assert_eq!(route.next_cell, 5);
            let continuous = nav.continuous_title_route(route.clone()).unwrap();
            assert_eq!(
                continuous
                    .cells
                    .iter()
                    .map(|cell| cell.vob_id)
                    .collect::<Vec<_>>(),
                [vob, 5]
            );
            assert_eq!(continuous.next_cell, 6);
            nav.position_at_sector(26).unwrap();
            assert_eq!(nav.position.first_cell, 5);
            assert_eq!(nav.position.chapter, 3);
            nav.position_at_sector(sector).unwrap();
            assert_eq!(
                nav.position.first_cell, 2,
                "resume uses angle block origin, not selected-angle index"
            );
            assert_eq!(nav.position.chapter, 2);
            let bounded = nav.through_chapter(continuous, 2).unwrap();
            assert_eq!(bounded.cells.len(), 1);
            assert!(bounded.stop_after);
            assert!(nav.through_chapter(route.clone(), 2).unwrap().stop_after);
            let next = nav.end(&route).unwrap().unwrap();
            assert_eq!(next.cells[0].vob_id, 5);
            assert_eq!(next.position.chapter, 3);
            assert_eq!(nav.machine.system[3], u16::from(angle));
            // A title button cannot switch the active angle, even together with audio.
            let before = nav.machine.system;
            let error = nav.activate([0x51, 0, 0, 0x81, 0, 0x84, 0, 0]).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<UnsupportedNavigation>()
                    .unwrap()
                    .feature,
                "live angle change"
            );
            assert_eq!(nav.machine.system, before);
        }
        let mut nav = Navigator::from_metadata(manager_fixture(3, 3), vec![set], 16384).unwrap();
        nav.machine.system[3] = 4;
        assert!(nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).is_err());
        assert_eq!(nav.position.domain, Domain::Manager);
    }

    #[test]
    fn continuous_title_cells_keep_commands_stills_and_gaps_as_boundaries() {
        for (still, command, gap, expected) in
            [(0, 0, 0, 2), (1, 0, 0, 1), (0, 1, 0, 1), (0, 0, 1, 1)]
        {
            let mut set = title_set_fixture();
            set[0x200] = 0x40;
            set[4100..4104].copy_from_slice(&311_u32.to_be_bytes());
            set[4115] = 2;
            set[4346..4348].copy_from_slice(&288_u16.to_be_bytes());
            for index in 0..2 {
                let at = 4352 + index * 24;
                set[at..at + 24].fill(0);
                set[at..at + 2]
                    .copy_from_slice(&(if index == 0 { 0_u16 } else { 0x0200 }).to_be_bytes());
                let first = u32::try_from(index).unwrap() * 10 + if index == 1 { gap } else { 0 };
                for (offset, value) in [(8, first), (16, first), (20, first + 9)] {
                    set[at + offset..at + offset + 4].copy_from_slice(&value.to_be_bytes());
                }
                set[4400 + index * 4..4404 + index * 4].copy_from_slice(&[
                    0,
                    1,
                    0,
                    u8::try_from(index).unwrap() + 1,
                ]);
            }
            set[4354] = still;
            set[4355] = command;
            if command != 0 {
                set[4100..4104].copy_from_slice(&431_u32.to_be_bytes());
                set[4340..4342].copy_from_slice(&400_u16.to_be_bytes());
                set[4516..4518].copy_from_slice(&1_u16.to_be_bytes());
                set[4518..4520].copy_from_slice(&15_u16.to_be_bytes());
            }
            let mut nav =
                Navigator::from_metadata(manager_fixture(1, 1), vec![set], 16384).unwrap();
            nav.title(false, 1, 1).unwrap();
            let ordinary = nav.route().unwrap();
            assert_eq!(ordinary.cells.len(), 1);
            let position = nav.position;
            let continuous = nav.continuous_title_route(ordinary).unwrap();
            assert_eq!(continuous.cells.len(), expected);
            assert_eq!(
                nav.position, position,
                "planning must not execute navigation"
            );
        }
    }

    #[test]
    fn automatic_region_uses_one_permitted_bit_and_rejects_mismatches() {
        assert_eq!(select_region(0xfd, None, 1).unwrap(), 2);
        assert_eq!(select_region(0xfc, None, 2).unwrap(), 2);
        assert_eq!(select_region(0xfc, Some(1), 2).unwrap(), 1);
        assert_eq!(select_region(0, None, 0).unwrap(), 1);
        assert_eq!(select_region(0x7f, None, 1).unwrap(), 0x80);
        assert!(select_region(0xff, None, 1).is_err());
        assert!(select_region(0xfd, Some(1), 1).is_err());
    }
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

    fn gallery_fixture() -> Vec<u8> {
        // Independent literal IFO layout and VM commands; DVDInfo ifo/vmi syntax.
        let mut bytes = title_set_fixture();
        bytes[0x200] = 0x40;
        for (at, value) in [(2052, 23_u32), (4100, 1023), (4108, 32), (4116, 512)] {
            bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        for (at, value) in [(4096, 2_u16), (2064, 1), (2066, 2), (2068, 2), (2070, 1)] {
            bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
        }
        bytes[4128..].fill(0);
        for (base, cells, programs, sector) in [(4128, 3_u8, 2_u8, 0_u32), (4608, 1, 1, 30)] {
            bytes[base + 2] = programs;
            bytes[base + 3] = cells;
            let positions = 240 + u16::from(cells) * 24;
            let commands = positions + u16::from(cells) * 4;
            for (offset, value) in [(228, commands), (230, 236), (232, 240), (234, positions)] {
                bytes[base + offset..base + offset + 2].copy_from_slice(&value.to_be_bytes());
            }
            bytes[base + 236] = 1;
            if programs == 2 {
                bytes[base + 237] = 3;
            }
            for cell in 0..usize::from(cells) {
                let at = base + 240 + cell * 24;
                bytes[at] = 2;
                bytes[at + 2] = 255;
                let first = sector + u32::try_from(cell).unwrap() * 10;
                for (offset, value) in [(8, first), (12, first), (16, first), (20, first + 9)] {
                    bytes[at + offset..at + offset + 4].copy_from_slice(&value.to_be_bytes());
                }
                let id = base + usize::from(positions) + cell * 4;
                bytes[id..id + 2].copy_from_slice(&1_u16.to_be_bytes());
                bytes[id + 3] = u8::try_from(cell + 1).unwrap();
            }
            let at = base + usize::from(commands);
            bytes[at..at + 2].copy_from_slice(&1_u16.to_be_bytes());
            bytes[at + 6..at + 8].copy_from_slice(&15_u16.to_be_bytes());
            bytes[at + 8..at + 16].copy_from_slice(&[0x71, 0, 0, 0, 0, 123, 0, 0]);
        }
        bytes
    }

    #[test]
    fn gallery_links_use_program_map_and_restart_without_pre_commands() {
        let mut nav =
            Navigator::from_metadata(manager_fixture(1, 3), vec![gallery_fixture()], 16384)
                .unwrap();
        nav.title(false, 1, 1).unwrap();
        nav.machine.general[0] = 456;
        nav.position.first_cell = 2; // Interior cell of program 1.
        let next = nav.activate([0x20, 1, 0, 0, 0, 0, 4, 6]).unwrap().unwrap();
        assert_eq!((next.position.first_cell, next.position.chapter), (3, 2));
        assert_eq!(
            (
                nav.machine.system[6],
                nav.machine.system[7],
                nav.machine.system[8]
            ),
            (1, 2, 1024)
        );
        let top = nav.activate([0x20, 1, 0, 0, 0, 0, 8, 1]).unwrap().unwrap();
        assert_eq!(top.position, next.position);
        assert_eq!(nav.machine.system[8], 2048);
        let previous = nav.activate([0x20, 1, 0, 0, 0, 0, 0, 7]).unwrap().unwrap();
        assert_eq!(
            (previous.position.first_cell, previous.position.chapter),
            (1, 1)
        );
        assert_eq!(nav.machine.general[0], 456);
    }

    #[test]
    fn gallery_boundaries_require_authored_wrap_and_keep_chapter_registers() {
        let mut nav =
            Navigator::from_metadata(manager_fixture(1, 3), vec![gallery_fixture()], 16384)
                .unwrap();
        nav.title(false, 1, 2).unwrap();
        let before = (nav.position, nav.machine.system);
        assert!(nav.activate([0x20, 1, 0, 0, 0, 0, 4, 6]).is_err());
        assert_eq!((nav.position, nav.machine.system), before);
        let wrap = nav.activate([0x20, 4, 0, 0, 0, 0, 0, 2]).unwrap().unwrap();
        assert_eq!((wrap.position.pgc, wrap.position.chapter), (2, 3));
        assert_eq!((nav.machine.system[6], nav.machine.system[7]), (2, 3));
        let back = nav.activate([0x20, 4, 0, 0, 0, 0, 0, 1]).unwrap().unwrap();
        assert_eq!((back.position.pgc, back.position.chapter), (1, 1));
        assert_eq!((nav.machine.system[6], nav.machine.system[7]), (1, 1));
        assert_eq!(nav.machine.general[0], 123); // PGC links do run pre-commands.
        let before = (nav.position, nav.machine.system);
        assert!(nav.activate([0x20, 1, 0, 0, 0, 0, 4, 7]).is_err());
        assert_eq!((nav.position, nav.machine.system), before);
    }

    #[test]
    fn platform_buffers_are_borrowed_and_metadata_budget_is_enforced() {
        let manager = manager_fixture(1, 1);
        let set = title_set_fixture();
        let total = manager.len() + set.len();
        assert!(
            Navigator::from_metadata(manager.as_slice(), vec![set.as_slice()], total - 1).is_err()
        );
        assert!(Navigator::from_metadata(manager.as_slice(), Vec::new(), total).is_err());
        let mut nav =
            Navigator::from_metadata(manager.as_slice(), vec![set.as_slice()], total).unwrap();
        assert_eq!(nav.manager.as_ptr(), manager.as_ptr());
        assert_eq!(nav.sets[0].unwrap().as_ptr(), set.as_ptr());
        assert_eq!(nav.machine.system[20], 1);
        nav.set_player_region(2).unwrap();
        assert_eq!(nav.machine.system[20], 2);
        assert!(nav.set_player_region(0).is_err());
        assert_eq!(nav.machine.system[20], 2);
        nav.title(false, 1, 1).unwrap();
        assert_eq!(nav.position.domain, Domain::Title(1));
        assert!(nav.menu(720_000).unwrap().is_none());
    }

    #[test]
    fn lazy_preview_loads_once_and_restores_vm_before_real_navigation() {
        let mut manager = manager_fixture(1, 1);
        manager[62..64].copy_from_slice(&2_u16.to_be_bytes());
        let set = title_set_fixture();
        let mut lazy = Navigator::from_manager(manager.clone(), 32768).unwrap();
        let mut eager =
            Navigator::from_metadata(manager, vec![set.clone(), set.clone()], 32768).unwrap();
        lazy.machine.seed_random(7);
        eager.machine.seed_random(7);
        let operation = |nav: &mut Navigator<Vec<u8>>| {
            nav.machine.general[0] += 1;
            nav.machine
                .execute([0x78, 0, 0, 5, 0, 6, 0, 0])
                .map_err(invalid)?;
            nav.resume_tick = Some(123);
            nav.title(false, 1, 1)?;
            Ok(nav.position)
        };
        let expected = operation(&mut eager).unwrap();
        let mut loaded = Vec::new();
        let before = format!("{:?}", lazy.machine);
        let position = lazy.position;
        let preview = lazy
            .resolve(
                |nav| nav.preview(operation),
                |number| {
                    loaded.push(number);
                    Ok(set.clone())
                },
            )
            .unwrap();
        assert_eq!(preview, expected);
        assert_eq!(format!("{:?}", lazy.machine), before);
        assert_eq!(lazy.position, position);
        assert!(lazy.resume_tick.is_none());
        assert!(!lazy.stopped);
        let failure: Result<()> = lazy.preview(|nav| {
            operation(nav)?;
            nav.resume = Some((nav.position, 456));
            nav.stopped = true;
            Err("preview failed".into())
        });
        assert!(failure.is_err());
        assert_eq!(format!("{:?}", lazy.machine), before);
        assert_eq!(lazy.position, position);
        assert!(lazy.resume.is_none());
        assert!(lazy.resume_tick.is_none());
        assert!(!lazy.stopped);
        let route = lazy
            .resolve(operation, |_| panic!("preview already loaded this set"))
            .unwrap();
        assert_eq!(loaded, [1]); // Unused title set 2 stays unloaded.
        assert_eq!(route, expected);
        assert_eq!(
            format!("{:?}", lazy.machine),
            format!("{:?}", eager.machine)
        );
        assert_eq!(lazy.machine.general[0], 1);
        assert_eq!(lazy.resume_tick, eager.resume_tick);
        lazy.resolve(|nav| nav.title(false, 1, 1), |_| panic!("already loaded"))
            .unwrap();
        assert!(lazy.sets[1].is_none());
    }

    #[test]
    fn lazy_load_errors_preserve_navigation_and_budget() {
        let manager = manager_fixture(1, 1);
        let set = title_set_fixture();
        for failure in 0..3 {
            let budget = manager.len() + set.len() - usize::from(failure == 2);
            let mut nav = Navigator::from_manager(manager.clone(), budget).unwrap();
            let position = nav.position;
            let result = nav.resolve(
                |nav| {
                    nav.machine.general[0] = 9;
                    nav.resume = Some((nav.position, 456));
                    nav.title(false, 1, 1)
                },
                |_| match failure {
                    0 => Err("read failed".into()),
                    1 => Ok(vec![0; 16]),
                    _ => Ok(set.clone()),
                },
            );
            assert!(result.is_err());
            assert_eq!(nav.position, position);
            assert_eq!(nav.machine.general[0], 0);
            assert!(nav.resume.is_none());
            assert!(nav.sets[0].is_none());
            assert_eq!(nav.retained, manager.len());
        }
    }

    #[test]
    fn same_set_menu_jump_resolves_zero_to_the_active_menu_set() {
        let mut manager = manager_fixture(1, 1);
        manager[62..64].copy_from_slice(&2_u16.to_be_bytes());
        let mut nav = Navigator::from_manager(manager, 16384).unwrap();
        nav.position.domain = Domain::Menu(2);
        for (set, expected) in [(0, 2), (1, 1)] {
            let error = nav.activate([0x30, 6, 0, 1, set, 0x87, 0, 0]).unwrap_err();
            assert_eq!(error.downcast_ref::<MissingTitleSet>().unwrap().0, expected);
        }
    }

    #[test]
    fn absent_menu_preserves_title_and_resume_state() {
        let mut nav =
            Navigator::from_metadata(manager_fixture(1, 1), vec![title_set_fixture()], 16384)
                .unwrap();
        nav.title(false, 1, 1).unwrap();
        let position = nav.position;
        nav.resume = Some((position, 123));
        nav.resume_tick = Some(456);
        for _ in 0..2 {
            assert!(nav.menu(720_000).unwrap().is_none());
            assert_eq!(nav.position, position);
            assert_eq!(nav.resume.unwrap().1, 123);
            assert_eq!(nav.resume_tick, Some(456));
            assert!(!nav.stopped);
        }
    }
}
