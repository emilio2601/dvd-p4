//! A conservative direct-title route. No VMG first-play or general DVD VM.
use crate::{Cell, Error, ProgramChain, Title, TitleSet};

/// Failure to select a supported sequential title.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionError {
    Metadata(Error),
    ChapterRange,
    ChapterCount,
    NonSequentialTitle,
    MultipleProgramChains,
    ChapterOrder,
    NavigationCommands,
    ProgramChainLinks,
    StillOrShuffle,
    CellNavigation,
    ClockDiscontinuity,
    CellOrder,
    StreamAttributes,
    AudioSelection,
    SubtitleSelection,
}

impl From<Error> for SelectionError {
    fn from(error: Error) -> Self {
        Self::Metadata(error)
    }
}

/// Audio codec supported by the direct-title player.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioCodec {
    Lpcm,
    Ac3,
    Dts,
    Mp2,
}

/// IFO-selected physical audio stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioStream {
    pub codec: AudioCodec,
    pub stream_number: u8,
    pub channels: u8,
    /// DVD LPCM source format. Other codecs use 48 kHz signed 16-bit output.
    pub lpcm: Option<LpcmAttributes>,
}

/// Validated DVD-Video LPCM stream attributes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LpcmAttributes {
    pub sample_rate_hz: u32,
    pub bits_per_sample: u8,
}

impl LpcmAttributes {
    /// Decode the width and rate fields. Reject reserved codes and rates above
    /// the DVD-Video LPCM limit of 6.144 Mbit/s.
    #[must_use]
    pub const fn from_byte(format: u8, channels: u8) -> Option<Self> {
        let bits_per_sample = match format >> 6 {
            0 => 16,
            1 => 20,
            2 => 24,
            _ => return None,
        };
        let sample_rate_hz = match (format >> 4) & 3 {
            0 => 48_000,
            1 => 96_000,
            _ => return None,
        };
        if format & 8 != 0
            || (sample_rate_hz as u64 * bits_per_sample as u64 * channels as u64) > 6_144_000
        {
            return None;
        }
        Some(Self {
            sample_rate_hz,
            bits_per_sample,
        })
    }
}
impl AudioStream {
    /// Returns the private substream ID, or the MPEG audio PES stream ID.
    #[must_use]
    pub const fn substream_id(self) -> u8 {
        match self.codec {
            AudioCodec::Lpcm => 0xa0 | self.stream_number,
            AudioCodec::Ac3 => 0x80 | self.stream_number,
            AudioCodec::Dts => 0x88 | self.stream_number,
            AudioCodec::Mp2 => 0xc0 | self.stream_number,
        }
    }
}

/// One logical subtitle track mapped to a native-presentation SPU stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubtitleStream {
    pub stream_number: u8,
    pub language: Option<[u8; 2]>,
}

/// Validated cell route for an inclusive range of chapters in one title.
#[derive(Clone, Copy, Debug)]
pub struct LinearTitle<'a> {
    pgc: ProgramChain<'a>,
    pgc_number: u16,
    first_cell: u8,
    last_cell: u8,
    audio: Option<AudioStream>,
}

impl<'a> LinearTitle<'a> {
    /// Selects a direct title/chapter entry without running first-play commands.
    /// `last_chapter=None` means the last chapter of the title.
    ///
    /// # Errors
    /// Rejects unsupported navigation, stream attributes, or invalid ranges.
    pub fn select(
        title: Title,
        set: TitleSet<'a>,
        first_chapter: u16,
        last_chapter: Option<u16>,
    ) -> Result<Self, SelectionError> {
        Self::select_audio(title, set, first_chapter, last_chapter, 1)
    }

    /// Select a one-based logical audio stream through the PGC mapping.
    ///
    /// # Errors
    /// Rejects unavailable audio, unsupported formats, and invalid routes.
    pub fn select_audio(
        title: Title,
        set: TitleSet<'a>,
        first_chapter: u16,
        last_chapter: Option<u16>,
        audio_number: u16,
    ) -> Result<Self, SelectionError> {
        let local = u16::from(title.title_in_set);
        let count = set.chapter_count(local)?;
        if count != title.chapters {
            return Err(SelectionError::ChapterCount);
        }
        let last_chapter = last_chapter.unwrap_or(count);
        if first_chapter == 0 || first_chapter > last_chapter || last_chapter > count {
            return Err(SelectionError::ChapterRange);
        }
        if title.angles != 1 || title.playback_flags & 0xc0 != 0 {
            return Err(SelectionError::NonSequentialTitle);
        }
        let first = set.chapter(local, 1)?;
        let pgc = set.pgc(first.pgc)?;
        let mut previous = 0;
        for number in 1..=count {
            let chapter = set.chapter(local, number)?;
            if chapter.pgc != first.pgc {
                return Err(SelectionError::MultipleProgramChains);
            }
            if chapter.program <= previous || (number == 1 && chapter.program != 1) {
                return Err(SelectionError::ChapterOrder);
            }
            previous = chapter.program;
        }
        validate_navigation(pgc)?;
        if set.file.byte(0x200)? & 0xc0 != 0x40 || set.file.word(0x254)? > 32 {
            return Err(SelectionError::StreamAttributes);
        }
        let audio = if set.file.word(0x202)? == 0 {
            None
        } else {
            Some(validate_streams(set, pgc, audio_number)?)
        };
        let first_cell = pgc.program_cell(set.chapter(local, first_chapter)?.program)?;
        let last_cell = if last_chapter < count {
            pgc.program_cell(set.chapter(local, last_chapter + 1)?.program)? - 1
        } else {
            pgc.cell_count()
        };
        let mut previous_end = None;
        for number in first_cell..=last_cell {
            let cell = pgc.cell(u16::from(number))?;
            // High byte: angle block/type, interleave, seamless angle.
            // Low byte: all bits outside the described restricted flag are unknown.
            if cell.category & 0xf5bf != 0 || cell.still_seconds != 0 || cell.command != 0 {
                return Err(SelectionError::CellNavigation);
            }
            if number != first_cell && cell.category & 0x0200 != 0 {
                return Err(SelectionError::ClockDiscontinuity);
            }
            if previous_end.is_some_and(|end| cell.first_sector <= end) {
                return Err(SelectionError::CellOrder);
            }
            previous_end = Some(cell.last_sector);
        }
        Ok(Self {
            pgc,
            pgc_number: first.pgc,
            first_cell,
            last_cell,
            audio,
        })
    }

    /// Returns a validated audio track and its ISO 639 language bytes.
    ///
    /// # Errors
    /// Rejects unavailable tracks and unsupported formats.
    pub fn audio_track(
        self,
        set: TitleSet<'a>,
        number: u16,
    ) -> Result<(AudioStream, Option<[u8; 2]>), SelectionError> {
        let stream = validate_streams(set, self.pgc, number)?;
        let offset = 0x204 + usize::from(number - 1) * 8;
        let language = if set.file.byte(offset)? & 0x0c == 4 {
            let code = [set.file.byte(offset + 2)?, set.file.byte(offset + 3)?];
            code.iter().all(u8::is_ascii_lowercase).then_some(code)
        } else {
            None
        };
        Ok((stream, language))
    }

    /// Resolves a one-based logical subtitle track for the title's native aspect.
    /// # Errors
    /// Rejects undeclared tracks, unsupported coding, and absent PGC mappings.
    pub fn subtitle_track(
        self,
        set: TitleSet<'a>,
        number: u16,
    ) -> Result<SubtitleStream, SelectionError> {
        if !(1..=32).contains(&number) {
            return Err(SelectionError::SubtitleSelection);
        }
        let logical = u8::try_from(number - 1).map_err(|_| SelectionError::SubtitleSelection)?;
        let attributes = set.subtitle(logical)?;
        let stream_number = self
            .pgc
            .subpicture(logical, set.video(false)?.aspect)?
            .ok_or(SelectionError::SubtitleSelection)?;
        Ok(SubtitleStream {
            stream_number,
            language: attributes.language,
        })
    }

    /// Returns the selected program chain's DVD Y/Cr/Cb palette.
    #[must_use]
    pub fn subtitle_palette(self) -> [u32; 16] {
        self.pgc.palette()
    }

    #[must_use]
    pub const fn audio(self) -> Option<AudioStream> {
        self.audio
    }

    #[must_use]
    pub const fn pgc_number(self) -> u16 {
        self.pgc_number
    }
    #[must_use]
    pub const fn first_cell(self) -> u8 {
        self.first_cell
    }
    #[must_use]
    pub const fn last_cell(self) -> u8 {
        self.last_cell
    }

    /// Returns one selected cell by its PGC cell number.
    ///
    /// # Errors
    /// Rejects a cell outside the selection.
    pub fn cell(self, number: u8) -> Result<Cell, SelectionError> {
        if number < self.first_cell || number > self.last_cell {
            return Err(SelectionError::ChapterRange);
        }
        Ok(self.pgc.cell(u16::from(number))?)
    }
}

fn validate_navigation(pgc: ProgramChain<'_>) -> Result<(), SelectionError> {
    if pgc.playback_mode() != 0 || pgc.still_seconds() != 0 {
        return Err(SelectionError::StillOrShuffle);
    }
    for at in [0x9c, 0x9e, 0xa0] {
        if pgc.view.word(at)? != 0 {
            return Err(SelectionError::ProgramChainLinks);
        }
    }
    match pgc.command_counts()? {
        [0, 0, 0] => Ok(()),
        [0, 1, 0] => {
            let commands = pgc.subtable(0xe4, 16)?;
            if commands.bytes[8..16] == [0x30, 0x01, 0, 0, 0, 0, 0, 0] {
                Ok(())
            } else {
                Err(SelectionError::NavigationCommands)
            }
        }
        _ => Err(SelectionError::NavigationCommands),
    }
}

fn validate_streams(
    set: TitleSet<'_>,
    pgc: ProgramChain<'_>,
    number: u16,
) -> Result<AudioStream, SelectionError> {
    let file = set.file;
    let count = file.word(0x202)?;
    if count == 0 || count > 8 || number == 0 || number > count {
        return Err(SelectionError::AudioSelection);
    }
    if file.byte(0x200)? & 0xc0 != 0x40 || file.word(0x254)? > 32 {
        return Err(SelectionError::StreamAttributes);
    }
    let index = usize::from(number - 1);
    let control = pgc.view.word(0x0c + index * 2)?;
    if control & 0x8000 == 0 {
        return Err(SelectionError::AudioSelection);
    }
    if control & !0x8700 != 0 {
        return Err(SelectionError::StreamAttributes);
    }
    let attribute = file.byte(0x204 + index * 8)?;
    let format = file.byte(0x205 + index * 8)?;
    // No karaoke, multichannel extensions, reserved rate, or unknown width.
    if attribute & 0x13 != 0 || format & 0x08 != 0 {
        return Err(SelectionError::StreamAttributes);
    }
    let channels = (format & 7) + 1;
    let codec = match attribute >> 5 {
        0 if channels <= 6 => AudioCodec::Ac3,
        4 if LpcmAttributes::from_byte(format, channels).is_some() => AudioCodec::Lpcm,
        6 => AudioCodec::Dts,
        2 if channels <= 2 && format & 0xc0 == 0 => AudioCodec::Mp2,
        _ => return Err(SelectionError::StreamAttributes),
    };
    if codec != AudioCodec::Lpcm && format & 0x30 != 0 {
        return Err(SelectionError::StreamAttributes);
    }
    Ok(AudioStream {
        codec,
        channels,
        stream_number: ((control >> 8) & 7) as u8,
        lpcm: if codec == AudioCodec::Lpcm {
            LpcmAttributes::from_byte(format, channels)
        } else {
            None
        },
    })
}
