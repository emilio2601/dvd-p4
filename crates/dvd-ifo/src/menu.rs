//! Menu table syntax: `docs/DVD_MENUS.md`.
use crate::{
    ErrorKind, ProgramChain, Result, TitleSet, VideoManager, View, index, object, table,
    validate_offsets,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Aspect {
    Standard,
    Wide,
}
impl Aspect {
    #[must_use]
    pub const fn ratio(self) -> (u16, u16) {
        match self {
            Self::Standard => (4, 3),
            Self::Wide => (16, 9),
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoAttributes {
    pub aspect: Aspect,
    pub width: u16,
    pub height: u16,
    pub pan_scan_allowed: bool,
    pub letterbox_allowed: bool,
}
impl VideoAttributes {
    fn read(file: View<'_>, offset: usize) -> Result<Self> {
        let a = file.byte(offset)?;
        let b = file.byte(offset + 1)?;
        if a >> 6 != 1 || (a >> 4) & 3 > 1 {
            return Err(file.error(offset, ErrorKind::Reference));
        }
        let aspect = match (a >> 2) & 3 {
            0 => Aspect::Standard,
            3 => Aspect::Wide,
            _ => return Err(file.error(offset, ErrorKind::Reference)),
        };
        let size = (b >> 3) & 3;
        let width = match size {
            0 => 720,
            1 => 704,
            _ => 352,
        };
        let height = (if a & 0x10 == 0 { 480 } else { 576 }) / if size == 3 { 2 } else { 1 };
        Ok(Self {
            aspect,
            width,
            height,
            pan_scan_allowed: a & 2 == 0,
            letterbox_allowed: a & 1 == 0,
        })
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Menus<'a> {
    view: View<'a>,
    count: u16,
}
impl<'a> Menus<'a> {
    fn read(file: View<'a>, pointer: usize) -> Result<Option<Self>> {
        if file.dword(pointer)? == 0 {
            return Ok(None);
        }
        let view = table(file, pointer)?;
        let count = view.count(99)?;
        validate_offsets(view, count, 8, 4)?;
        let menus = Self { view, count };
        for n in 1..=count {
            menus.language(n)?;
        }
        Ok(Some(menus))
    }
    #[must_use]
    pub const fn language_count(self) -> u16 {
        self.count
    }
    /// # Errors
    /// Rejects an invalid language number or malformed PGC table.
    pub fn language(self, number: u16) -> Result<MenuLanguage<'a>> {
        let at = 8 + index(self.view, number, self.count, 8)?;
        let outer = object(self.view, number, self.count, 8, 4)?;
        let len = outer
            .address(4)?
            .checked_add(1)
            .ok_or(outer.error(4, ErrorKind::Bounds))?;
        let view = outer.slice(0, len)?;
        let count = view.count(1024)?;
        validate_offsets(view, count, 8, 4)?;
        let language = MenuLanguage {
            code: [self.view.byte(at)?, self.view.byte(at + 1)?],
            view,
            count,
        };
        for n in 1..=count {
            language.pgc(n)?;
        }
        Ok(language)
    }
    /// Uses the preferred language, or the first authored language.
    /// # Errors
    /// Rejects malformed tables.
    pub fn preferred(self, code: [u8; 2]) -> Result<MenuLanguage<'a>> {
        for n in 1..=self.count {
            let language = self.language(n)?;
            if language.code == code {
                return Ok(language);
            }
        }
        self.language(1)
    }
}
#[derive(Clone, Copy, Debug)]
pub struct MenuLanguage<'a> {
    pub code: [u8; 2],
    view: View<'a>,
    count: u16,
}
impl<'a> MenuLanguage<'a> {
    #[must_use]
    pub const fn pgc_count(self) -> u16 {
        self.count
    }
    /// # Errors
    /// Rejects invalid PGC references and malformed contents.
    pub fn pgc(self, number: u16) -> Result<ProgramChain<'a>> {
        let view = object(self.view, number, self.count, 8, 4)?;
        view.slice(0, 236)?;
        let pgc = ProgramChain { view };
        pgc.validate()?;
        Ok(pgc)
    }
    /// # Errors
    /// Rejects an absent menu entry.
    pub fn entry(self, kind: u8) -> Result<u16> {
        for n in 1..=self.count {
            if self.view.byte(8 + usize::from(n - 1) * 8)? == 0x80 | kind {
                return Ok(n);
            }
        }
        Err(self.view.error(0, ErrorKind::Reference))
    }
}
impl<'a> VideoManager<'a> {
    /// # Errors
    /// Rejects malformed menu tables.
    pub fn menus(self) -> Result<Option<Menus<'a>>> {
        Menus::read(self.file, 0xc8)
    }
    /// # Errors
    /// Rejects malformed first-play metadata.
    pub fn first_play(self) -> Result<Option<ProgramChain<'a>>> {
        let offset = self.file.address(0x84)?;
        if offset == 0 {
            return Ok(None);
        }
        let end = self
            .file
            .address(0x80)?
            .checked_add(1)
            .ok_or(self.file.error(0x80, ErrorKind::Bounds))?;
        if offset < 0x100 || offset >= end {
            return Err(self.file.error(0x84, ErrorKind::Offset));
        }
        let view = self.file.slice(offset, end - offset)?;
        view.slice(0, 236)?;
        let pgc = ProgramChain { view };
        pgc.validate()?;
        Ok(Some(pgc))
    }
    /// # Errors
    /// Rejects unsupported video attributes.
    pub fn menu_video(self) -> Result<VideoAttributes> {
        VideoAttributes::read(self.file, 0x100)
    }
    /// # Errors
    /// Rejects unsupported audio attributes or mappings.
    pub fn menu_audio(
        self,
        pgc: ProgramChain<'_>,
        number: u16,
    ) -> Result<Option<crate::AudioStream>> {
        audio(self.file, 0x102, pgc, number)
    }
}
/// One title subtitle stream. Numbers are zero-based logical PGC indices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Subtitle {
    pub number: u8,
    pub language: Option<[u8; 2]>,
    pub extension: u8,
}
impl<'a> TitleSet<'a> {
    /// # Errors
    /// Rejects stream counts above the DVD limit and truncated attributes.
    pub fn subtitle_count(self) -> Result<u8> {
        let count = self.file.word(0x254)?;
        if count > 32 {
            return Err(self.file.error(0x254, ErrorKind::Reference));
        }
        self.file.slice(0x256, usize::from(count) * 6)?;
        self.file.byte(0x255)
    }
    /// # Errors
    /// Rejects missing streams and coding modes other than two-bit RLE.
    pub fn subtitle(self, number: u8) -> Result<Subtitle> {
        if number >= self.subtitle_count()? {
            return Err(self.file.error(0x254, ErrorKind::Reference));
        }
        let at = 0x256 + usize::from(number) * 6;
        let flags = self.file.byte(at)?;
        if flags >> 5 != 0 {
            return Err(self.file.error(at, ErrorKind::Reference));
        }
        let code = [self.file.byte(at + 2)?, self.file.byte(at + 3)?];
        Ok(Subtitle {
            number,
            language: (flags & 3 == 1 && code.iter().all(u8::is_ascii_lowercase)).then_some(code),
            extension: self.file.byte(at + 5)?,
        })
    }

    /// # Errors
    /// Rejects malformed menu tables.
    pub fn menus(self) -> Result<Option<Menus<'a>>> {
        Menus::read(self.file, 0xd0)
    }
    /// # Errors
    /// Rejects unsupported video attributes.
    pub fn video(self, menu: bool) -> Result<VideoAttributes> {
        VideoAttributes::read(self.file, if menu { 0x100 } else { 0x200 })
    }
    /// # Errors
    /// Rejects unsupported audio attributes or mappings.
    pub fn audio(
        self,
        menu: bool,
        pgc: ProgramChain<'_>,
        number: u16,
    ) -> Result<Option<crate::AudioStream>> {
        audio(self.file, if menu { 0x102 } else { 0x202 }, pgc, number)
    }
}
fn audio(
    file: View<'_>,
    at: usize,
    pgc: ProgramChain<'_>,
    number: u16,
) -> Result<Option<crate::AudioStream>> {
    let count = file.word(at)?;
    if count == 0 {
        return Ok(None);
    }
    if count > 8 || number == 0 || number > count {
        return Err(file.error(at, ErrorKind::Reference));
    }
    let control = pgc.view.word(0x0c + usize::from(number - 1) * 2)?;
    if control & 0x8000 == 0 {
        return Ok(None);
    }
    if control & !0x8700 != 0 {
        return Err(file.error(at, ErrorKind::Reference));
    }
    let offset = at + 2 + usize::from(number - 1) * 8;
    let attribute = file.byte(offset)?;
    let format = file.byte(offset + 1)?;
    let channels = (format & 7) + 1;
    let codec = match attribute >> 5 {
        0 if channels <= 6 => crate::AudioCodec::Ac3,
        4 if crate::LpcmAttributes::from_byte(format, channels).is_some() => {
            crate::AudioCodec::Lpcm
        }
        6 => crate::AudioCodec::Dts,
        2 if channels <= 2 && format & 0xc0 == 0 => crate::AudioCodec::Mp2,
        _ => return Err(file.error(offset, ErrorKind::Reference)),
    };
    if attribute & 0x13 != 0 || format & 0x08 != 0 {
        return Err(file.error(offset, ErrorKind::Reference));
    }
    if codec != crate::AudioCodec::Lpcm && format & 0x30 != 0 {
        return Err(file.error(offset, ErrorKind::Reference));
    }
    Ok(Some(crate::AudioStream {
        codec,
        channels,
        stream_number: ((control >> 8) & 7) as u8,
        lpcm: if codec == crate::AudioCodec::Lpcm {
            crate::LpcmAttributes::from_byte(format, channels)
        } else {
            None
        },
    }))
}
#[derive(Clone, Copy, Debug)]
pub struct Commands<'a> {
    bytes: &'a [u8],
}
impl<'a> Commands<'a> {
    #[must_use]
    pub fn as_slice(self) -> &'a [[u8; 8]] {
        self.bytes.as_chunks::<8>().0
    }
}
// These accessors use the 236-byte header validated at construction.
#[allow(clippy::missing_panics_doc)]
impl<'a> ProgramChain<'a> {
    /// # Errors
    /// Rejects invalid command table indices or bounds. Tables: pre=0, post=1, cell=2.
    pub fn commands(self, kind: usize) -> Result<Commands<'a>> {
        let counts = self.command_counts()?;
        if kind > 2 {
            return Err(self.view.error(0xe4, ErrorKind::Reference));
        }
        if counts[kind] == 0 {
            return Ok(Commands { bytes: &[] });
        }
        let start = 8 + counts[..kind]
            .iter()
            .map(|v| usize::from(*v) * 8)
            .sum::<usize>();
        let table = self.subtable(0xe4, start + usize::from(counts[kind]) * 8)?;
        Ok(Commands {
            bytes: &table.bytes[start..],
        })
    }
    #[must_use]
    pub fn palette(self) -> [u32; 16] {
        core::array::from_fn(|n| {
            self.view
                .dword(0xa4 + n * 4)
                .expect("PGC header is checked")
        })
    }
    #[must_use]
    pub fn links(self) -> [u16; 3] {
        core::array::from_fn(|n| self.view.word(0x9c + n * 2).expect("PGC header is checked"))
    }
    #[must_use]
    pub fn prohibited_operations(self) -> u32 {
        self.view.dword(8).expect("PGC header is checked")
    }
    /// Native presentation mapping: 4:3 or wide. No legacy conversion.
    /// # Errors
    /// Rejects invalid logical stream numbers.
    pub fn subpicture(self, number: u8, aspect: Aspect) -> Result<Option<u8>> {
        if number >= 32 {
            return Err(self.view.error(0x1c, ErrorKind::Reference));
        }
        let at = 0x1c + usize::from(number) * 4;
        if self.view.byte(at)? & 0x80 == 0 {
            return Ok(None);
        }
        let value = self.view.byte(at + usize::from(aspect == Aspect::Wide))?;
        Ok(Some(value & 31))
    }
}
