//! Device-independent presentation formats and player selections.

/// One-based disc title and chapter selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChapterSelection {
    pub title: u16,
    pub chapter: u16,
}

/// Applied selection or rejected request after presentation configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectionResult {
    pub epoch: u32,
    pub selection: ChapterSelection,
    pub chapters: u16,
    pub applied: bool,
}

/// Canonical audio sample encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum SampleFormat {
    Signed16LittleEndian = 1,
    /// Signed 24-bit samples in three little-endian bytes. A 20-bit source
    /// uses the high 20 bits and sets the low four bits to zero.
    Signed24LittleEndian = 2,
}

impl SampleFormat {
    #[must_use]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Signed16LittleEndian => 2,
            Self::Signed24LittleEndian => 3,
        }
    }
}

/// Audio stream configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioConfig {
    pub epoch: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub format: SampleFormat,
}

impl AudioConfig {
    /// Byte count of one interleaved sample frame.
    #[must_use]
    pub const fn bytes_per_frame(self) -> usize {
        self.channels as usize * self.format.bytes_per_sample()
    }

    /// Supported PCM rates and channel counts for the companion link.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        matches!(self.sample_rate, 44_100 | 48_000 | 96_000)
            && self.channels >= 1
            && self.channels <= 8
    }
}

/// Output setup for an epoch. Silent routes need no audio device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioSetup {
    Pcm(AudioConfig),
    Silent { epoch: u32 },
}
impl AudioSetup {
    #[must_use]
    pub const fn epoch(self) -> u32 {
        match self {
            Self::Pcm(config) => config.epoch,
            Self::Silent { epoch } => epoch,
        }
    }
}

/// Producer completion for PCM in one epoch. The sample index is exclusive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioEnd {
    pub epoch: u32,
    pub end_sample: u64,
}

/// Metadata and borrowed interleaved PCM samples.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioData<'a> {
    pub epoch: u32,
    pub pts_90khz: u64,
    pub first_sample: u64,
    pub frames: u32,
    pub samples_le: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PixelFormat {
    Yuv420Planar = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum VideoRange {
    Limited = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ColourMatrix {
    Bt601 = 1,
}

/// Video stream configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoConfig {
    pub epoch: u32,
    pub width: u16,
    pub height: u16,
    pub pixel_format: PixelFormat,
    pub range: VideoRange,
    pub matrix: ColourMatrix,
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    pub display_aspect_num: u16,
    pub display_aspect_den: u16,
}

/// Timing and visible byte length of one decoded video frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoFrame {
    pub epoch: u32,
    pub pts_90khz: u64,
    pub duration_90khz: u32,
    pub data_len: u32,
    pub picture_flags: u16,
}

/// Audio device progress. Rendered frames count consumed samples, not queued samples.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Clock {
    pub epoch: u32,
    pub sample_rate: u32,
    pub rendered_frames: u64,
    pub monotonic_ns: u64,
    pub queued_frames: u32,
    pub underruns: u32,
}

/// End-of-stream reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum EndReason {
    Complete = 0,
    MediaRemoved = 1,
    DecodeFailed = 2,
}

/// End of a presentation epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndStream {
    pub epoch: u32,
    pub reason: EndReason,
}

impl ChapterSelection {
    pub const BEGINNING: Self = Self {
        title: 1,
        chapter: 1,
    };
}

impl VideoFrame {
    pub const TOP_FIELD_FIRST: u16 = 1 << 0;
    pub const REPEAT_FIRST_FIELD: u16 = 1 << 1;
    pub const PROGRESSIVE_FRAME: u16 = 1 << 2;
    /// The frame has a complete native-coordinate RGBA DVD overlay.
    pub const HAS_DVD_OVERLAY: u16 = 1 << 3;
    /// The DVD overlay remains visible when normal subtitles are disabled.
    pub const FORCED_DVD_OVERLAY: u16 = 1 << 4;
    pub const ALL_FLAGS: u16 = Self::TOP_FIELD_FIRST
        | Self::REPEAT_FIRST_FIELD
        | Self::PROGRESSIVE_FRAME
        | Self::HAS_DVD_OVERLAY
        | Self::FORCED_DVD_OVERLAY;
}

impl VideoConfig {
    /// Whether the configuration fits the current DVD video output subset.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        self.width != 0
            && self.width <= 720
            && self.width.is_multiple_of(2)
            && self.height != 0
            && self.height <= 576
            && self.height.is_multiple_of(2)
            && self.frame_rate_num != 0
            && self.frame_rate_den != 0
            && self.display_aspect_num != 0
            && self.display_aspect_den != 0
    }

    /// Packed visible Y, Cb, Cr byte count.
    ///
    /// # Errors
    ///
    /// Returns an error if the configured dimensions overflow the byte count.
    pub fn frame_bytes(self) -> Result<u32, super::PresentationError> {
        u32::from(self.width)
            .checked_mul(u32::from(self.height))
            .and_then(|luma| luma.checked_add(luma / 2))
            .ok_or(super::PresentationError::TimelineOverflow)
    }
}

/// User input after device-specific keys or buttons have been translated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlayerCommand {
    Chapter(ChapterSelection),
    /// Activate an authored menu button. Zero means the current default.
    MenuButton(u8),
    Pause(bool),
    /// Absolute target on the 720 kHz presentation clock.
    Seek(u64),
    Audio(AudioSelection),
    Captions(CaptionChannel),
    Subtitles(bool),
    Subtitle(SubtitleSelection),
}

/// Authoritative pause state for the current output epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PauseState {
    pub epoch: u32,
    pub paused: bool,
}

/// Engine-owned presentation preferences for one output epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayState {
    pub epoch: u32,
    pub captions: CaptionChannel,
    pub subtitles: bool,
}

/// Logical IFO audio selection and supported-track bit mask (track 1 is bit 0).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioSelection {
    pub track: u16,
}
/// Audio route state. Track zero and an empty map mean this route has no audio.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioSelectionResult {
    pub epoch: u32,
    pub track: u16,
    pub available: u8,
    pub applied: bool,
}

/// Initial disc selection, independent of input and transport adapters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaybackStart {
    pub selection: ChapterSelection,
    pub audio: AudioSelection,
}

/// Caption output selection. Zero is off; 1 through 4 select CC1 through CC4.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CaptionChannel(u8);
impl CaptionChannel {
    pub const OFF: Self = Self(0);
    #[must_use]
    pub const fn from_number(number: u8) -> Option<Self> {
        if number <= 4 {
            Some(Self(number))
        } else {
            None
        }
    }
    #[must_use]
    pub const fn number(self) -> u8 {
        self.0
    }
    #[must_use]
    pub const fn next(self) -> Self {
        Self((self.0 + 1) % 5)
    }
    #[must_use]
    pub const fn screen_index(self) -> Option<usize> {
        if self.0 == 0 {
            None
        } else {
            Some((self.0 - 1) as usize)
        }
    }
}

#[cfg(test)]
mod caption_selection_tests {
    use super::*;
    #[test]
    fn caption_selection_cycles_and_rejects_non_channels() {
        let mut channel = CaptionChannel::OFF;
        assert_eq!(channel.screen_index(), None);
        for n in 1..=4 {
            channel = channel.next();
            assert_eq!(channel.number(), n);
            assert_eq!(channel.screen_index(), Some(usize::from(n - 1)));
            assert_eq!(CaptionChannel::from_number(n), Some(channel));
        }
        assert_eq!(channel.next(), CaptionChannel::OFF);
        for n in 5..=255 {
            assert!(CaptionChannel::from_number(n).is_none());
        }
    }
}

/// Time-search request or resolved result for one output epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeekPosition {
    pub epoch: u32,
    pub tick_720khz: u64,
}

/// One-based logical IFO subtitle track. Visibility is a separate preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubtitleSelection {
    pub track: u16,
}

/// Subtitle route state. Track zero means this route has no supported subtitles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubtitleSelectionResult {
    pub epoch: u32,
    pub track: u16,
    pub available: u32,
    pub applied: bool,
}
