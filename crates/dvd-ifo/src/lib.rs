#![no_std]
//! Borrowed DVD IFO metadata. Syntax sources and subset rules: `docs/DVD_FORMATS.md`.
//! Successful parsing is not authorization to execute a linear playback path.

/// A byte position in the supplied IFO and its rejection reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error {
    pub offset: usize,
    pub kind: ErrorKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    Bounds,
    Signature,
    Count,
    Offset,
    Reference,
    SectorRange,
}

mod menu;
pub use menu::{Aspect, Commands, MenuLanguage, Menus, Subtitle, VideoAttributes};

mod linear;
pub use linear::{
    AudioCodec, AudioStream, LinearTitle, LpcmAttributes, SelectionError, SubtitleStream,
};
mod route;
pub use route::{VobRead, locate_vob};
mod time_map;
pub use time_map::TimeMap;

type Result<T> = core::result::Result<T, Error>;

#[derive(Clone, Copy, Debug)]
struct View<'a> {
    bytes: &'a [u8],
    base: usize,
}

impl View<'_> {
    fn error(self, offset: usize, kind: ErrorKind) -> Error {
        Error {
            offset: self.base.saturating_add(offset),
            kind,
        }
    }

    fn slice(self, offset: usize, len: usize) -> Result<Self> {
        let end = offset
            .checked_add(len)
            .ok_or(self.error(offset, ErrorKind::Bounds))?;
        let bytes = self
            .bytes
            .get(offset..end)
            .ok_or(self.error(offset, ErrorKind::Bounds))?;
        Ok(Self {
            bytes,
            base: self.base + offset,
        })
    }

    fn byte(self, offset: usize) -> Result<u8> {
        Ok(self.slice(offset, 1)?.bytes[0])
    }

    fn word(self, offset: usize) -> Result<u16> {
        let b = self.slice(offset, 2)?.bytes;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn dword(self, offset: usize) -> Result<u32> {
        let b = self.slice(offset, 4)?.bytes;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn address(self, offset: usize) -> Result<usize> {
        usize::try_from(self.dword(offset)?).map_err(|_| self.error(offset, ErrorKind::Bounds))
    }

    fn count(self, maximum: u16) -> Result<u16> {
        let count = self.word(0)?;
        if count == 0 || count > maximum {
            return Err(self.error(0, ErrorKind::Count));
        }
        Ok(count)
    }
}

fn header<'a>(bytes: &'a [u8], signature: &[u8; 12], minimum: usize) -> Result<View<'a>> {
    let input = View { bytes, base: 0 };
    if input.slice(0, 12)?.bytes != signature {
        return Err(input.error(0, ErrorKind::Signature));
    }
    let len = input
        .address(0x1c)?
        .checked_add(1)
        .and_then(|n| n.checked_mul(2048))
        .ok_or(input.error(0x1c, ErrorKind::Bounds))?;
    let file = input.slice(0, len)?;
    let mat_len = file
        .address(0x80)?
        .checked_add(1)
        .ok_or(file.error(0x80, ErrorKind::Bounds))?;
    if mat_len < minimum {
        return Err(file.error(0x80, ErrorKind::Offset));
    }
    file.slice(0, mat_len)?;
    Ok(file)
}

fn table(file: View<'_>, pointer: usize) -> Result<View<'_>> {
    let start = file
        .address(pointer)?
        .checked_mul(2048)
        .ok_or(file.error(pointer, ErrorKind::Bounds))?;
    if start <= file.address(0x80)? {
        return Err(file.error(pointer, ErrorKind::Offset));
    }
    let head = file.slice(start, 8)?;
    let len = head
        .address(4)?
        .checked_add(1)
        .ok_or(head.error(4, ErrorKind::Bounds))?;
    if len < 8 {
        return Err(head.error(4, ErrorKind::Bounds));
    }
    file.slice(start, len)
}

fn index(view: View<'_>, number: u16, count: u16, stride: usize) -> Result<usize> {
    if number == 0 || number > count {
        return Err(view.error(0, ErrorKind::Reference));
    }
    Ok(usize::from(number - 1) * stride)
}

/// A title sector relative to the concatenation of `VTS_nn_1.VOB` through `VTS_nn_9.VOB`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct VobSector(pub u32);

/// VMG title metadata. The title-set address is intentionally not used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Title {
    pub playback_flags: u8,
    pub angles: u8,
    pub chapters: u16,
    pub title_set: u8,
    pub title_in_set: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct VideoManager<'a> {
    file: View<'a>,
    titles: View<'a>,
    count: u16,
    title_sets: u16,
}

impl<'a> VideoManager<'a> {
    /// Reads VMG titles. Other VMG tables are not interpreted.
    ///
    /// # Errors
    /// Rejects invalid signatures, lengths, counts, and title-set references.
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let file = header(bytes, b"DVDVIDEO-VMG", 0xe0)?;
        let title_sets = file.word(0x3e)?;
        if !(1..=99).contains(&title_sets) {
            return Err(file.error(0x3e, ErrorKind::Count));
        }
        let titles = table(file, 0xc4)?;
        let count = titles.count(99)?;
        titles.slice(8, usize::from(count) * 12)?;
        let result = Self {
            file,
            titles,
            count,
            title_sets,
        };
        for n in 1..=count {
            result.title(n)?;
        }
        Ok(result)
    }

    #[must_use]
    pub const fn title_count(self) -> u16 {
        self.count
    }

    #[must_use]
    pub const fn title_set_count(self) -> u16 {
        self.title_sets
    }

    /// Returns the VMG category byte that marks forbidden regions.
    /// Source: `DVDInfo` IFO headers, VMG category at 0x22, byte 1.
    #[must_use]
    pub fn prohibited_regions(self) -> u8 {
        self.file.bytes[0x23]
    }

    /// Returns a title by its one-based disc number.
    ///
    /// # Errors
    /// Rejects an invalid number or malformed title entry.
    pub fn title(self, number: u16) -> Result<Title> {
        let v = self
            .titles
            .slice(8 + index(self.titles, number, self.count, 12)?, 12)?;
        let title = Title {
            playback_flags: v.byte(0)?,
            angles: v.byte(1)?,
            chapters: v.word(2)?,
            title_set: v.byte(6)?,
            title_in_set: v.byte(7)?,
        };
        if title.angles == 0 || title.angles > 9 || title.chapters == 0 {
            return Err(v.error(1, ErrorKind::Count));
        }
        if title.title_set == 0
            || u16::from(title.title_set) > self.title_sets
            || title.title_in_set == 0
            || title.title_in_set > 99
        {
            return Err(v.error(6, ErrorKind::Reference));
        }
        Ok(title)
    }
}

/// One chapter's one-based program-chain and program numbers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Chapter {
    pub pgc: u16,
    pub program: u16,
}

#[derive(Clone, Copy, Debug)]
pub struct TitleSet<'a> {
    file: View<'a>,
    chapters: View<'a>,
    pgcs: View<'a>,
    titles: u16,
    chains: u16,
}

impl<'a> TitleSet<'a> {
    /// Reads title chapters and PGC metadata, with checked cross-references.
    ///
    /// # Errors
    /// Rejects malformed bounds, overlapping tables, or invalid references.
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let file = header(bytes, b"DVDVIDEO-VTS", 0xe8)?;
        let chapters = table(file, 0xc8)?;
        let pgcs = table(file, 0xcc)?;
        if overlaps(chapters, pgcs) {
            return Err(pgcs.error(0, ErrorKind::Offset));
        }
        let titles = chapters.count(99)?;
        let chains = pgcs.count(1024)?;
        validate_offsets(chapters, titles, 4, 0)?;
        validate_offsets(pgcs, chains, 8, 4)?;
        let result = Self {
            file,
            chapters,
            pgcs,
            titles,
            chains,
        };
        for n in 1..=chains {
            result.pgc(n)?.validate()?;
        }
        for n in 1..=titles {
            let entries = result.chapter_list(n)?;
            result.chapter_count(n)?;
            if entries.bytes.is_empty() || !entries.bytes.len().is_multiple_of(4) {
                return Err(entries.error(0, ErrorKind::Count));
            }
            for part in entries.bytes.as_chunks::<4>().0 {
                let chain = result.pgc(u16::from_be_bytes([part[0], part[1]]))?;
                chain.program_cell(u16::from_be_bytes([part[2], part[3]]))?;
            }
        }
        Ok(result)
    }

    #[must_use]
    pub const fn title_count(self) -> u16 {
        self.titles
    }

    #[must_use]
    pub const fn pgc_count(self) -> u16 {
        self.chains
    }

    /// Reports the two title-video line-21 caption flags in `VTS_V_ATR`.
    /// A zero value permits a seek without prior caption memory only when the
    /// authored IFO accurately describes its video stream.
    #[must_use]
    pub fn has_declared_captions(self) -> bool {
        self.file.bytes[0x201] & 0xc0 != 0
    }

    fn chapter_list(self, title: u16) -> Result<View<'a>> {
        object(self.chapters, title, self.titles, 4, 0)
    }

    /// # Errors
    /// Rejects an invalid title number or a chapter count above 65,535.
    pub fn chapter_count(self, title: u16) -> Result<u16> {
        let entries = self.chapter_list(title)?;
        u16::try_from(entries.bytes.len() / 4).map_err(|_| entries.error(0, ErrorKind::Count))
    }

    /// Returns a chapter by its one-based title and chapter numbers.
    ///
    /// # Errors
    /// Rejects an invalid title or chapter number.
    pub fn chapter(self, title: u16, number: u16) -> Result<Chapter> {
        let entries = self.chapter_list(title)?;
        let offset = index(entries, number, self.chapter_count(title)?, 4)?;
        Ok(Chapter {
            pgc: entries.word(offset)?,
            program: entries.word(offset + 2)?,
        })
    }

    /// # Errors
    /// Rejects an invalid PGC number or PGC bounds.
    pub fn pgc(self, number: u16) -> Result<ProgramChain<'a>> {
        let view = object(self.pgcs, number, self.chains, 8, 4)?;
        view.slice(0, 236)?;
        Ok(ProgramChain { view })
    }
}

fn overlaps(a: View<'_>, b: View<'_>) -> bool {
    a.base < b.base + b.bytes.len() && b.base < a.base + a.bytes.len()
}

fn validate_offsets(view: View<'_>, count: u16, stride: usize, field: usize) -> Result<()> {
    let head = 8 + usize::from(count) * stride;
    view.slice(0, head)?;
    let mut previous = head - 1;
    for n in 0..usize::from(count) {
        let at = 8 + n * stride + field;
        let start = view.address(at)?;
        if start <= previous || start >= view.bytes.len() {
            return Err(view.error(at, ErrorKind::Offset));
        }
        previous = start;
    }
    Ok(())
}

fn object(
    view: View<'_>,
    number: u16,
    count: u16,
    stride: usize,
    field: usize,
) -> Result<View<'_>> {
    let at = 8 + index(view, number, count, stride)? + field;
    let start = view.address(at)?;
    let end = if number < count {
        view.address(at + stride)?
    } else {
        view.bytes.len()
    };
    let len = end
        .checked_sub(start)
        .ok_or(view.error(at, ErrorKind::Offset))?;
    view.slice(start, len)
}

/// Cell metadata. Sector endpoints are inclusive; flags are not executed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cell {
    pub category: u16,
    pub still_seconds: u8,
    pub command: u8,
    pub first_sector: VobSector,
    pub last_vobu_start: VobSector,
    pub last_sector: VobSector,
    pub vob_id: u16,
    pub cell_id: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct ProgramChain<'a> {
    view: View<'a>,
}

impl<'a> ProgramChain<'a> {
    #[must_use]
    pub fn program_count(self) -> u8 {
        self.view.bytes[2]
    }

    #[must_use]
    pub fn cell_count(self) -> u8 {
        self.view.bytes[3]
    }

    #[must_use]
    pub fn playback_mode(self) -> u8 {
        self.view.bytes[0xa2]
    }

    #[must_use]
    pub fn still_seconds(self) -> u8 {
        self.view.bytes[0xa3]
    }

    fn subtable(self, pointer: usize, len: usize) -> Result<View<'a>> {
        let offset = usize::from(self.view.word(pointer)?);
        if offset < 236 {
            return Err(self.view.error(pointer, ErrorKind::Offset));
        }
        self.view.slice(offset, len)
    }

    /// Counts of opaque pre, post, and cell commands. No commands are executed.
    ///
    /// # Errors
    /// Rejects a malformed command table.
    pub fn command_counts(self) -> Result<[u16; 3]> {
        if self.view.word(0xe4)? == 0 {
            return Ok([0; 3]);
        }
        let commands = self.subtable(0xe4, 8)?;
        Ok([commands.word(0)?, commands.word(2)?, commands.word(4)?])
    }

    /// # Errors
    /// Rejects an invalid one-based program number or map entry.
    pub fn program_cell(self, number: u16) -> Result<u8> {
        let map = self.subtable(0xe6, usize::from(self.program_count()))?;
        let cell = map.byte(index(map, number, u16::from(self.program_count()), 1)?)?;
        if cell == 0 || cell > self.cell_count() {
            return Err(map.error(usize::from(number - 1), ErrorKind::Reference));
        }
        Ok(cell)
    }

    /// # Errors
    /// Rejects an invalid one-based cell number or sector range.
    pub fn cell(self, number: u16) -> Result<Cell> {
        let offset = index(self.view, number, u16::from(self.cell_count()), 24)?;
        let playback = self
            .subtable(0xe8, usize::from(self.cell_count()) * 24)?
            .slice(offset, 24)?;
        let position = self
            .subtable(0xea, usize::from(self.cell_count()) * 4)?
            .slice(usize::from(number - 1) * 4, 4)?;
        let cell = Cell {
            category: playback.word(0)?,
            still_seconds: playback.byte(2)?,
            command: playback.byte(3)?,
            first_sector: VobSector(playback.dword(8)?),
            last_vobu_start: VobSector(playback.dword(16)?),
            last_sector: VobSector(playback.dword(20)?),
            vob_id: position.word(0)?,
            cell_id: position.byte(3)?,
        };
        if cell.first_sector > cell.last_vobu_start || cell.last_vobu_start > cell.last_sector {
            return Err(playback.error(8, ErrorKind::SectorRange));
        }
        if cell.vob_id == 0 || cell.cell_id == 0 {
            return Err(position.error(0, ErrorKind::Reference));
        }
        Ok(cell)
    }

    fn validate(self) -> Result<()> {
        let programs = self.program_count();
        let cells = self.cell_count();
        if (programs == 0) != (cells == 0) || programs > cells {
            return Err(self.view.error(2, ErrorKind::Count));
        }
        let maps = if cells == 0 {
            for pointer in [0xe6, 0xe8, 0xea] {
                if self.view.word(pointer)? != 0 {
                    return Err(self.view.error(pointer, ErrorKind::Offset));
                }
            }
            [self.view.slice(236, 0)?; 3]
        } else {
            [
                self.subtable(0xe6, usize::from(programs))?,
                self.subtable(0xe8, usize::from(cells) * 24)?,
                self.subtable(0xea, usize::from(cells) * 4)?,
            ]
        };
        for (i, a) in maps.iter().enumerate() {
            for b in &maps[i + 1..] {
                if overlaps(*a, *b) {
                    return Err(b.error(0, ErrorKind::Offset));
                }
            }
        }
        let counts = self.command_counts()?;
        if self.view.word(0xe4)? != 0 {
            let count: usize = counts.iter().map(|n| usize::from(*n)).sum();
            if count > 128 {
                return Err(self.view.error(0xe4, ErrorKind::Count));
            }
            let commands = self.subtable(0xe4, 8 + count * 8)?;
            let end = usize::from(commands.word(6)?);
            if end + 1 != commands.bytes.len() {
                return Err(commands.error(6, ErrorKind::Bounds));
            }
            for map in maps {
                if overlaps(commands, map) {
                    return Err(commands.error(0, ErrorKind::Offset));
                }
            }
        }
        let mut previous = 0;
        for n in 1..=u16::from(programs) {
            let cell = self.program_cell(n)?;
            if cell <= previous || (n == 1 && cell != 1) {
                return Err(maps[0].error(usize::from(n - 1), ErrorKind::Reference));
            }
            previous = cell;
        }
        for n in 1..=u16::from(cells) {
            if u16::from(self.cell(n)?.command) > counts[2] {
                return Err(self.view.error(0xe8, ErrorKind::Reference));
            }
        }
        Ok(())
    }
}
