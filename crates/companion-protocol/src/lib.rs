#![no_std]
#![doc = "DVD-P4 host companion framing and A/V payload codecs."]

#[cfg(test)]
extern crate std;

pub use dvd_p4_mmc::wire::{
    ERROR_PREFIX_LEN, ErrorCode, MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES, MAX_MMC_TRANSFER,
    WireError as MmcWireError, WireMmcData, WireMmcRequest,
    decode_completion as decode_mmc_completion, decode_data as decode_mmc_data, decode_error,
    encode_completion as encode_mmc_completion, encode_data as encode_mmc_data, encode_error,
};

/// Fixed-size wire encoding for a player value. No transport is required by
/// the player type itself.
pub trait PayloadCodec: Sized {
    type Encoded: AsRef<[u8]>;
    const LEN: usize;
    #[must_use]
    fn encode(self) -> Self::Encoded;
    /// # Errors
    /// Rejects malformed or unsupported payloads.
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError>;
}

pub mod overlay;

pub use dvd_p4_player_core::PresentationClock;

pub use dvd_p4_player_core::presentation::{
    AudioConfig, AudioData, AudioEnd, AudioSetup, ChapterSelection, Clock, ColourMatrix, EndReason,
    EndStream, PixelFormat, SampleFormat, SelectionResult, VideoConfig, VideoFrame, VideoRange,
};

/// Fixed frame-header size.
pub const HEADER_LEN: usize = 16;
/// Marks the final chunk or complete fixed-size message.
pub const FLAG_END: u16 = 1;

/// Leading bytes of every frame header.
pub const MAGIC: [u8; 4] = *b"D4AV";

/// Required or negotiated endpoint features.
pub mod features {
    /// Raw MMC request service.
    pub const MMC: u32 = 1 << 0;
    /// Canonical PCM delivery.
    pub const AUDIO: u32 = 1 << 1;
    /// Planar YUV420 delivery.
    pub const VIDEO: u32 = 1 << 2;
    /// Rendered-sample presentation clock reports.
    pub const CLOCK: u32 = 1 << 3;
    /// Start at authored first-play and follow DVD navigation routes.
    pub const FIRST_PLAY: u32 = 1 << 4;
    /// Semantic DVD menu input and explicit menu state.
    pub const MENU_INPUT: u32 = 1 << 5;
    /// Reuse the immediately prior decoded DVD overlay rectangle.
    pub const OVERLAY_REUSE: u32 = 1 << 8;
    /// Complete M3 feature set.
    pub const M3: u32 = MMC | AUDIO | VIDEO | CLOCK;
}

/// A host input in DVD source coordinates. The epoch rejects stale clicks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NavInput {
    pub epoch: u32,
    pub action: NavAction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NavAction {
    Up,
    Down,
    Left,
    Right,
    Activate,
    Select(u8),
    /// Numeric menu selection. The receiver applies the current menu offset.
    Numeric(u16),
    Point {
        x: u16,
        y: u16,
        activate: bool,
    },
    RootMenu,
}

impl PayloadCodec for NavInput {
    type Encoded = [u8; 12];
    const LEN: usize = 12;

    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 12];
        bytes[..4].copy_from_slice(&self.epoch.to_le_bytes());
        match self.action {
            NavAction::Up => bytes[4] = 1,
            NavAction::Down => bytes[4] = 2,
            NavAction::Left => bytes[4] = 3,
            NavAction::Right => bytes[4] = 4,
            NavAction::Activate => bytes[4] = 5,
            NavAction::Select(button) => {
                bytes[4] = 6;
                bytes[5] = button;
            }
            NavAction::Point { x, y, activate } => {
                bytes[4] = if activate { 8 } else { 7 };
                bytes[6..8].copy_from_slice(&x.to_le_bytes());
                bytes[8..10].copy_from_slice(&y.to_le_bytes());
            }
            NavAction::RootMenu => bytes[4] = 9,
            NavAction::Numeric(number) => {
                bytes[4] = 10;
                bytes[6..8].copy_from_slice(&number.to_le_bytes());
            }
        }
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let bytes: &[u8; 12] = bytes
            .try_into()
            .map_err(|_| ProtocolError::InvalidValue("navigation input length"))?;
        if bytes[10..] != [0, 0] {
            return Err(ProtocolError::InvalidValue("navigation input reserved"));
        }
        let action = match bytes[4] {
            1..=5 if bytes[5..10] == [0; 5] => match bytes[4] {
                1 => NavAction::Up,
                2 => NavAction::Down,
                3 => NavAction::Left,
                4 => NavAction::Right,
                _ => NavAction::Activate,
            },
            6 if bytes[6..10] == [0; 4] && (1..=36).contains(&bytes[5]) => {
                NavAction::Select(bytes[5])
            }
            7 | 8 if bytes[5] == 0 => NavAction::Point {
                x: u16::from_le_bytes([bytes[6], bytes[7]]),
                y: u16::from_le_bytes([bytes[8], bytes[9]]),
                activate: bytes[4] == 8,
            },
            9 if bytes[5..10] == [0; 5] => NavAction::RootMenu,
            10 if bytes[5] == 0 && bytes[8..10] == [0; 2] => {
                let number = u16::from_le_bytes([bytes[6], bytes[7]]);
                if !(1..=291).contains(&number) {
                    return Err(ProtocolError::InvalidValue("numeric button number"));
                }
                NavAction::Numeric(number)
            }
            _ => return Err(ProtocolError::InvalidValue("navigation input action")),
        };
        Ok(Self {
            epoch: u32::from_le_bytes(bytes[..4].try_into().expect("four bytes")),
            action,
        })
    }
}

/// Current navigator domain and selected button for host input gating.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MenuState {
    pub epoch: u32,
    pub menu: bool,
    pub waiting: bool,
    pub unsupported: bool,
    pub count: u8,
    pub selected: u8,
}

impl PayloadCodec for MenuState {
    type Encoded = [u8; 8];
    const LEN: usize = 8;

    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&self.epoch.to_le_bytes());
        bytes[4] = u8::from(self.menu) | (u8::from(self.unsupported) << 1);
        bytes[5] = u8::from(self.waiting);
        bytes[6] = self.count;
        bytes[7] = self.selected;
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let bytes: &[u8; 8] = bytes
            .try_into()
            .map_err(|_| ProtocolError::InvalidValue("menu state length"))?;
        if bytes[4] > 3
            || bytes[5] > 1
            || bytes[6] > 36
            || bytes[7] > bytes[6]
            || (bytes[4] & 1 == 0 && bytes[6] != 0)
        {
            return Err(ProtocolError::InvalidValue("menu state value"));
        }
        Ok(Self {
            epoch: u32::from_le_bytes(bytes[..4].try_into().expect("four bytes")),
            menu: bytes[4] & 1 != 0,
            unsupported: bytes[4] & 2 != 0,
            waiting: bytes[5] != 0,
            count: bytes[6],
            selected: bytes[7],
        })
    }
}

#[cfg(test)]
mod navigation_wire_tests {
    use super::*;

    #[test]
    fn numeric_input_preserves_wide_user_number_and_reserved_fields() {
        let input = NavInput {
            epoch: 7,
            action: NavAction::Numeric(291),
        };
        assert_eq!(input.encode(), [7, 0, 0, 0, 10, 0, 35, 1, 0, 0, 0, 0]);
        assert_eq!(NavInput::decode(&input.encode()), Ok(input));
        for number in [0, 292, u16::MAX] {
            assert!(
                NavInput::decode(
                    &NavInput {
                        epoch: 7,
                        action: NavAction::Numeric(number)
                    }
                    .encode()
                )
                .is_err()
            );
        }
        for at in [5, 8, 9, 10, 11] {
            let mut bad = input.encode();
            bad[at] = 1;
            assert!(NavInput::decode(&bad).is_err());
        }
    }

    #[test]
    fn input_has_epoch_and_rejects_reserved_or_invalid_actions() {
        let input = NavInput {
            epoch: 7,
            action: NavAction::Point {
                x: 719,
                y: 479,
                activate: true,
            },
        };
        let encoded = input.encode();
        assert_eq!(encoded, [7, 0, 0, 0, 8, 0, 207, 2, 223, 1, 0, 0]);
        assert_eq!(NavInput::decode(&encoded), Ok(input));
        let mut bad = encoded;
        bad[10] = 1;
        assert!(NavInput::decode(&bad).is_err());
        bad = encoded;
        bad[4] = 10;
        assert!(NavInput::decode(&bad).is_err());
        bad = NavInput {
            epoch: 7,
            action: NavAction::Select(1),
        }
        .encode();
        bad[5] = 37;
        assert!(NavInput::decode(&bad).is_err());
    }

    #[test]
    fn menu_state_bounds_selected_button() {
        let state = MenuState {
            epoch: 3,
            menu: true,
            waiting: true,
            unsupported: false,
            count: 36,
            selected: 2,
        };
        assert_eq!(MenuState::decode(&state.encode()), Ok(state));
        let rejected = MenuState {
            unsupported: true,
            ..state
        };
        assert_eq!(rejected.encode(), [3, 0, 0, 0, 3, 1, 36, 2]);
        assert_eq!(MenuState::decode(&rejected.encode()), Ok(rejected));
        let mut flags = rejected.encode();
        flags[4] = 4;
        assert!(MenuState::decode(&flags).is_err());
        let mut bad = state.encode();
        bad[7] = 37;
        assert!(MenuState::decode(&bad).is_err());
    }
}

/// message kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum FrameKind {
    Hello = 0x01,
    Capabilities = 0x02,
    MmcRequest = 0x10,
    MmcData = 0x11,
    MmcComplete = 0x12,
    AudioConfig = 0x20,
    AudioData = 0x21,
    AudioEnd = 0x22,
    VideoConfig = 0x30,
    VideoFrame = 0x31,
    VideoData = 0x32,
    OverlayData = 0x33,
    OverlayReuse = 0x37,
    OverlayRefresh = 0x38,
    Credit = 0x40,
    Clock = 0x41,
    EndStream = 0x42,
    VideoClock = 0x43,
    SelectChapter = 0x50,
    SelectionResult = 0x51,
    SetPaused = 0x52,
    PauseState = 0x53,
    SelectAudio = 0x54,
    AudioSelectionResult = 0x55,
    Seek = 0x56,
    SeekResult = 0x57,
    SelectSubtitle = 0x58,
    SubtitleSelectionResult = 0x59,
    SetOverlayState = 0x5a,
    OverlayState = 0x5b,
    NavInput = 0x5c,
    MenuState = 0x5d,
    MenuOverlay = 0x5e,
    Error = 0x7f,
}

impl TryFrom<u8> for FrameKind {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, u8> {
        match value {
            0x01 => Ok(Self::Hello),
            0x02 => Ok(Self::Capabilities),
            0x10 => Ok(Self::MmcRequest),
            0x11 => Ok(Self::MmcData),
            0x12 => Ok(Self::MmcComplete),
            0x20 => Ok(Self::AudioConfig),
            0x21 => Ok(Self::AudioData),
            0x22 => Ok(Self::AudioEnd),
            0x30 => Ok(Self::VideoConfig),
            0x31 => Ok(Self::VideoFrame),
            0x32 => Ok(Self::VideoData),
            0x33 => Ok(Self::OverlayData),
            0x37 => Ok(Self::OverlayReuse),
            0x38 => Ok(Self::OverlayRefresh),
            0x40 => Ok(Self::Credit),
            0x41 => Ok(Self::Clock),
            0x42 => Ok(Self::EndStream),
            0x43 => Ok(Self::VideoClock),
            0x50 => Ok(Self::SelectChapter),
            0x51 => Ok(Self::SelectionResult),
            0x52 => Ok(Self::SetPaused),
            0x53 => Ok(Self::PauseState),
            0x54 => Ok(Self::SelectAudio),
            0x55 => Ok(Self::AudioSelectionResult),
            0x56 => Ok(Self::Seek),
            0x57 => Ok(Self::SeekResult),
            0x58 => Ok(Self::SelectSubtitle),
            0x59 => Ok(Self::SubtitleSelectionResult),
            0x5a => Ok(Self::SetOverlayState),
            0x5b => Ok(Self::OverlayState),
            0x5c => Ok(Self::NavInput),
            0x5d => Ok(Self::MenuState),
            0x5e => Ok(Self::MenuOverlay),
            0x7f => Ok(Self::Error),
            value => Err(value),
        }
    }
}

/// Validated fixed frame header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    pub kind: FrameKind,
    pub flags: u16,
    pub id: u32,
    pub payload_len: u32,
}

/// Fully assembled borrowed frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame<'a> {
    /// Validated header.
    pub header: FrameHeader,
    /// Payload bytes, valid until the decoder is called again.
    pub payload: &'a [u8],
}

/// Result of consuming one arbitrary link chunk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeProgress<'a> {
    /// Prefix consumed from the supplied input.
    pub consumed: usize,
    /// Parser status after consuming that prefix.
    pub status: DecodeStatus<'a>,
}

/// Incremental frame-decoder status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeStatus<'a> {
    /// More bytes are required.
    NeedInput,
    /// One complete frame is available.
    Frame(Frame<'a>),
    /// Fatal framing failure; reset the whole session.
    Error(ProtocolError),
}

/// Incremental decoder that does not depend on USB packet boundaries.
pub struct FrameDecoder<'a> {
    scratch: &'a mut [u8],
    header_bytes: [u8; HEADER_LEN],
    header_used: usize,
    payload_used: usize,
    pending: Option<FrameHeader>,
    faulted: bool,
}

impl<'a> FrameDecoder<'a> {
    /// Creates a decoder with caller-owned bounded payload storage.
    #[must_use]
    pub fn new(scratch: &'a mut [u8]) -> Self {
        Self {
            scratch,
            header_bytes: [0; HEADER_LEN],
            header_used: 0,
            payload_used: 0,
            pending: None,
            faulted: false,
        }
    }

    /// Clears all partial-frame state and lifts the fault so the decoder can
    /// realign after a host-side resync.
    pub fn reset(&mut self) {
        self.header_used = 0;
        self.payload_used = 0;
        self.pending = None;
        self.faulted = false;
    }

    /// Consumes bytes through at most one complete frame.
    pub fn push<'decoder>(&'decoder mut self, input: &[u8]) -> DecodeProgress<'decoder> {
        if self.faulted {
            return DecodeProgress {
                consumed: 0,
                status: DecodeStatus::Error(ProtocolError::Faulted),
            };
        }

        let mut consumed = 0;
        if self.pending.is_none() {
            let take = (HEADER_LEN - self.header_used).min(input.len());
            self.header_bytes[self.header_used..self.header_used + take]
                .copy_from_slice(&input[..take]);
            self.header_used += take;
            consumed += take;
            if self.header_used != HEADER_LEN {
                return DecodeProgress {
                    consumed,
                    status: DecodeStatus::NeedInput,
                };
            }
            let header = match FrameHeader::decode(&self.header_bytes) {
                Ok(header) => header,
                Err(error) => return self.fail(consumed, error),
            };
            let Ok(required) = usize::try_from(header.payload_len) else {
                return self.fail(consumed, ProtocolError::LengthOverflow);
            };
            if required > self.scratch.len() {
                return self.fail(
                    consumed,
                    ProtocolError::ScratchTooSmall {
                        required,
                        available: self.scratch.len(),
                    },
                );
            }
            self.pending = Some(header);
        }

        let Some(header) = self.pending else {
            return self.fail(consumed, ProtocolError::Faulted);
        };
        let Ok(payload_len) = usize::try_from(header.payload_len) else {
            return self.fail(consumed, ProtocolError::LengthOverflow);
        };
        let take = (payload_len - self.payload_used).min(input.len() - consumed);
        self.scratch[self.payload_used..self.payload_used + take]
            .copy_from_slice(&input[consumed..consumed + take]);
        self.payload_used += take;
        consumed += take;
        if self.payload_used != payload_len {
            return DecodeProgress {
                consumed,
                status: DecodeStatus::NeedInput,
            };
        }

        self.header_used = 0;
        self.payload_used = 0;
        self.pending = None;
        DecodeProgress {
            consumed,
            status: DecodeStatus::Frame(Frame {
                header,
                payload: &self.scratch[..payload_len],
            }),
        }
    }

    fn fail(&mut self, consumed: usize, error: ProtocolError) -> DecodeProgress<'_> {
        self.faulted = true;
        DecodeProgress {
            consumed,
            status: DecodeStatus::Error(error),
        }
    }
}

impl FrameHeader {
    /// Encodes the stable little-endian header.
    #[must_use]
    pub fn encode(self) -> [u8; HEADER_LEN] {
        let mut bytes = [0; HEADER_LEN];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4] = self.kind as u8;
        bytes[6..8].copy_from_slice(&self.flags.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.id.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.payload_len.to_le_bytes());
        bytes
    }

    /// Decodes and validates magic, padding, kind, flags, identifier class,
    /// and bounded payload length.
    ///
    /// # Errors
    ///
    /// Returns a stable framing error for the first invalid field.
    pub fn decode(bytes: &[u8; HEADER_LEN]) -> Result<Self, ProtocolError> {
        if bytes[..4] != MAGIC {
            return Err(ProtocolError::BadMagic);
        }
        if bytes[5] != 0 {
            return Err(ProtocolError::ReservedHeader);
        }
        let kind = FrameKind::try_from(bytes[4]).map_err(ProtocolError::UnknownKind)?;
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        if flags & !FLAG_END != 0 {
            return Err(ProtocolError::ReservedFlags(flags));
        }
        let id = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let requires_id = matches!(
            kind,
            FrameKind::MmcRequest
                | FrameKind::MmcData
                | FrameKind::MmcComplete
                | FrameKind::AudioData
                | FrameKind::VideoFrame
                | FrameKind::VideoData
                | FrameKind::OverlayData
                | FrameKind::OverlayReuse
                | FrameKind::SelectChapter
                | FrameKind::SetPaused
                | FrameKind::SelectAudio
                | FrameKind::Seek
                | FrameKind::SeekResult
                | FrameKind::SelectSubtitle
                | FrameKind::SetOverlayState
                | FrameKind::NavInput
        );
        let requires_zero = !requires_id
            && !matches!(
                kind,
                FrameKind::Error
                    | FrameKind::SelectionResult
                    | FrameKind::PauseState
                    | FrameKind::AudioSelectionResult
                    | FrameKind::SubtitleSelectionResult
                    | FrameKind::OverlayState
            );
        if (requires_id && id == 0) || (requires_zero && id != 0) {
            return Err(ProtocolError::InvalidIdentifier { kind, id });
        }
        let payload_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        if payload_len > MAX_FRAME_PAYLOAD {
            return Err(ProtocolError::PayloadTooLarge(payload_len));
        }
        Ok(Self {
            kind,
            flags,
            id,
            payload_len,
        })
    }
}

/// Protocol framing or payload error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtocolError {
    BadMagic,
    ReservedHeader,
    UnknownKind(u8),
    ReservedFlags(u16),
    InvalidIdentifier { kind: FrameKind, id: u32 },
    PayloadTooLarge(u32),
    InvalidPayloadLength { expected: usize, actual: usize },
    ReservedPayload,
    InvalidValue(&'static str),
    LengthOverflow,
    ScratchTooSmall { required: usize, available: usize },
    Faulted,
}

/// Handshake limits and feature set.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities {
    pub max_frame_payload: u32,
    pub max_mmc_transfer: u32,
    pub features: u32,
    pub audio_credit_frames: u32,
    pub video_credit_frames: u16,
    pub max_video_width: u16,
    pub max_video_height: u16,
    /// Where the P4 starts reading the title. Meaningful host to P4 only.
    pub selection: ChapterSelection,
    /// Initial logical audio track, from 1 through 8.
    pub audio_track: u16,
    /// Six-channel device formats. Bits 0–3 select 48/96 kHz and S16/S24.
    pub surround_formats: u8,
}

impl PayloadCodec for ChapterSelection {
    type Encoded = [u8; 4];
    const LEN: usize = 4;
    fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u16(&mut bytes, 0, self.title);
        put_u16(&mut bytes, 2, self.chapter);
        bytes
    }
    /// # Errors
    /// Rejects zero title/chapter numbers or an incorrect payload length.
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        let value = Self {
            title: get_u16(bytes, 0),
            chapter: get_u16(bytes, 2),
        };
        if value.title == 0 || value.chapter == 0 {
            return Err(ProtocolError::InvalidValue("chapter selection"));
        }
        Ok(value)
    }
}

impl PayloadCodec for SelectionResult {
    type Encoded = [u8; 12];
    const LEN: usize = 12;
    fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.epoch);
        bytes[4..8].copy_from_slice(&self.selection.encode());
        put_u16(&mut bytes, 8, self.chapters);
        bytes[10] = u8::from(self.applied);
        bytes
    }
    /// # Errors
    /// Rejects invalid selection, status, epoch, counts or reserved fields.
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        let value = Self {
            epoch: get_u32(bytes, 0),
            selection: ChapterSelection::decode(&bytes[4..8])?,
            chapters: get_u16(bytes, 8),
            applied: bytes[10] == 1,
        };
        if bytes[11] != 0 {
            return Err(ProtocolError::ReservedPayload);
        }
        if value.epoch == 0
            || (value.chapters != 0 && value.chapters < value.selection.chapter)
            || bytes[10] > 1
        {
            return Err(ProtocolError::InvalidValue("selection result"));
        }
        Ok(value)
    }
}

impl Capabilities {
    pub const LEN: usize = 32;
    /// Format bit for six-channel PCM at the given rate and width.
    #[must_use]
    pub const fn surround_format_bit(sample_rate: u32, bits: u8) -> u8 {
        match (sample_rate, bits) {
            (48_000, 16) => 1,
            (48_000, 24) => 2,
            (96_000, 16) => 4,
            (96_000, 24) => 8,
            _ => 0,
        }
    }
    /// Whether the host can open this six-channel device format.
    #[must_use]
    pub const fn supports_surround(self, sample_rate: u32, bits: u8) -> bool {
        self.surround_formats & Self::surround_format_bit(sample_rate, bits) != 0
    }
    /// Minimum complete M3 capability set.
    pub const M3: Self = Self {
        max_frame_payload: MAX_FRAME_PAYLOAD,
        max_mmc_transfer: MAX_MMC_TRANSFER,
        features: features::M3,
        audio_credit_frames: 96_000,
        video_credit_frames: 35,
        max_video_width: 720,
        max_video_height: 576,
        selection: ChapterSelection::BEGINNING,
        audio_track: 1,
        surround_formats: 0,
    };

    #[must_use]
    pub fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.max_frame_payload);
        put_u32(&mut bytes, 4, self.max_mmc_transfer);
        put_u32(&mut bytes, 8, self.features);
        put_u32(&mut bytes, 12, self.audio_credit_frames);
        put_u16(&mut bytes, 16, self.video_credit_frames);
        put_u16(&mut bytes, 18, self.max_video_width);
        put_u16(&mut bytes, 20, self.max_video_height);
        put_u16(&mut bytes, 22, self.audio_track);
        bytes[24..28].copy_from_slice(&self.selection.encode());
        bytes[28] = self.surround_formats;
        bytes
    }

    /// Decodes and validates a handshake payload.
    ///
    /// # Errors
    ///
    /// Returns an error when the payload layout, reserved fields, or advertised
    /// transport limits are invalid.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if bytes[29..32] != [0; 3] {
            return Err(ProtocolError::ReservedPayload);
        }
        let selection = ChapterSelection::decode(&bytes[24..28])?;
        let result = Self {
            max_frame_payload: get_u32(bytes, 0),
            max_mmc_transfer: get_u32(bytes, 4),
            features: get_u32(bytes, 8),
            audio_credit_frames: get_u32(bytes, 12),
            video_credit_frames: get_u16(bytes, 16),
            max_video_width: get_u16(bytes, 18),
            max_video_height: get_u16(bytes, 20),
            selection,
            audio_track: get_u16(bytes, 22),
            surround_formats: bytes[28],
        };
        if result.surround_formats & !0x0f != 0 {
            return Err(ProtocolError::InvalidValue("surround formats"));
        }
        if !(1..=8).contains(&result.audio_track) {
            return Err(ProtocolError::InvalidValue("initial audio track"));
        }
        if result.max_frame_payload == 0
            || result.max_frame_payload > MAX_FRAME_PAYLOAD
            || result.max_mmc_transfer > MAX_MMC_TRANSFER
        {
            return Err(ProtocolError::InvalidValue("capability limit"));
        }
        Ok(result)
    }
}

impl PayloadCodec for AudioEnd {
    type Encoded = [u8; 12];
    const LEN: usize = 12;
    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 12];
        put_u32(&mut bytes, 0, self.epoch);
        put_u64(&mut bytes, 4, self.end_sample);
        bytes
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        Ok(Self {
            epoch: get_u32(bytes, 0),
            end_sample: get_u64(bytes, 4),
        })
    }
}

impl PayloadCodec for AudioSetup {
    type Encoded = [u8; 12];
    const LEN: usize = 12;
    fn encode(self) -> Self::Encoded {
        match self {
            Self::Pcm(config) => config.encode(),
            Self::Silent { epoch } => {
                let mut bytes = [0; 12];
                put_u32(&mut bytes, 0, epoch);
                bytes
            }
        }
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if bytes[4..] == [0; 8] {
            Ok(Self::Silent {
                epoch: get_u32(bytes, 0),
            })
        } else {
            AudioConfig::decode(bytes).map(Self::Pcm)
        }
    }
}

impl PayloadCodec for AudioConfig {
    type Encoded = [u8; 12];
    const LEN: usize = 12;

    fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.epoch);
        put_u32(&mut bytes, 4, self.sample_rate);
        bytes[8] = self.channels;
        bytes[9] = self.format as u8;
        bytes
    }

    /// Decodes a supported interleaved PCM configuration.
    ///
    /// # Errors
    ///
    /// Returns an error unless the payload describes a supported PCM format.
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if bytes[10..12] != [0, 0] {
            return Err(ProtocolError::ReservedPayload);
        }
        let format = match bytes[9] {
            1 => SampleFormat::Signed16LittleEndian,
            2 => SampleFormat::Signed24LittleEndian,
            _ => return Err(ProtocolError::InvalidValue("audio format")),
        };
        let config = Self {
            epoch: get_u32(bytes, 0),
            sample_rate: get_u32(bytes, 4),
            channels: bytes[8],
            format,
        };
        if !config.is_supported() {
            return Err(ProtocolError::InvalidValue("audio format"));
        }
        Ok(config)
    }
}

/// Wire prefix size for one PCM packet.
pub const AUDIO_DATA_PREFIX_LEN: usize = 24;

/// Encodes one canonical PCM packet.
///
/// # Errors
///
/// Returns an error for an empty or inconsistent sample count, arithmetic
/// overflow, a packet larger than the wire limit, or insufficient output space.
pub fn encode_audio_data(
    config: AudioConfig,
    pts_90khz: u64,
    first_sample: u64,
    frames: u32,
    samples_le: &[u8],
    dst: &mut [u8],
) -> Result<usize, ProtocolError> {
    let sample_bytes = usize::try_from(frames)
        .ok()
        .and_then(|value| value.checked_mul(config.bytes_per_frame()))
        .ok_or(ProtocolError::LengthOverflow)?;
    if !config.is_supported() || frames == 0 || sample_bytes != samples_le.len() {
        return Err(ProtocolError::InvalidValue("audio sample length"));
    }
    let required = AUDIO_DATA_PREFIX_LEN
        .checked_add(sample_bytes)
        .ok_or(ProtocolError::LengthOverflow)?;
    if required > MAX_FRAME_PAYLOAD as usize || dst.len() < required {
        return Err(ProtocolError::InvalidPayloadLength {
            expected: required,
            actual: dst.len(),
        });
    }
    put_u32(dst, 0, config.epoch);
    put_u64(dst, 4, pts_90khz);
    put_u64(dst, 12, first_sample);
    put_u32(dst, 20, frames);
    dst[24..required].copy_from_slice(samples_le);
    Ok(required)
}

/// Decodes one canonical PCM packet.
///
/// # Errors
///
/// Returns an error when the prefix or configured sample payload is invalid.
pub fn decode_audio_data(
    config: AudioConfig,
    bytes: &[u8],
) -> Result<AudioData<'_>, ProtocolError> {
    if !config.is_supported() {
        return Err(ProtocolError::InvalidValue("audio format"));
    }
    if bytes.len() < AUDIO_DATA_PREFIX_LEN {
        return Err(ProtocolError::InvalidPayloadLength {
            expected: AUDIO_DATA_PREFIX_LEN,
            actual: bytes.len(),
        });
    }
    let frames = get_u32(bytes, 20);
    let sample_bytes = usize::try_from(frames)
        .ok()
        .and_then(|value| value.checked_mul(config.bytes_per_frame()))
        .ok_or(ProtocolError::LengthOverflow)?;
    let expected = AUDIO_DATA_PREFIX_LEN
        .checked_add(sample_bytes)
        .ok_or(ProtocolError::LengthOverflow)?;
    if frames == 0 || bytes.len() != expected {
        return Err(ProtocolError::InvalidPayloadLength {
            expected,
            actual: bytes.len(),
        });
    }
    Ok(AudioData {
        epoch: get_u32(bytes, 0),
        pts_90khz: get_u64(bytes, 4),
        first_sample: get_u64(bytes, 12),
        frames,
        samples_le: &bytes[24..],
    })
}

impl PayloadCodec for VideoConfig {
    type Encoded = [u8; 24];
    const LEN: usize = 24;

    fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.epoch);
        put_u16(&mut bytes, 4, self.width);
        put_u16(&mut bytes, 6, self.height);
        bytes[8] = self.pixel_format as u8;
        bytes[9] = self.range as u8;
        bytes[10] = self.matrix as u8;
        put_u32(&mut bytes, 12, self.frame_rate_num);
        put_u32(&mut bytes, 16, self.frame_rate_den);
        put_u16(&mut bytes, 20, self.display_aspect_num);
        put_u16(&mut bytes, 22, self.display_aspect_den);
        bytes
    }

    /// Decodes the MVP video configuration.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid layout, reserved byte, unsupported pixel
    /// encoding, dimensions, or frame rate.
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if bytes[11] != 0 {
            return Err(ProtocolError::ReservedPayload);
        }
        let width = get_u16(bytes, 4);
        let height = get_u16(bytes, 6);
        let numerator = get_u32(bytes, 12);
        let denominator = get_u32(bytes, 16);
        let display_aspect_num = get_u16(bytes, 20);
        let display_aspect_den = get_u16(bytes, 22);
        if width == 0
            || height == 0
            || width > 720
            || height > 576
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || bytes[8..10] != [1, 1]
            || numerator == 0
            || denominator == 0
            || display_aspect_num == 0
            || display_aspect_den == 0
        {
            return Err(ProtocolError::InvalidValue("video format"));
        }
        Ok(Self {
            epoch: get_u32(bytes, 0),
            width,
            height,
            pixel_format: PixelFormat::Yuv420Planar,
            range: VideoRange::Limited,
            matrix: match bytes[10] {
                1 => ColourMatrix::Bt601,
                2 => ColourMatrix::Bt709,
                4 => ColourMatrix::Fcc,
                7 => ColourMatrix::Smpte240M,
                _ => return Err(ProtocolError::InvalidValue("video format")),
            },
            frame_rate_num: numerator,
            frame_rate_den: denominator,
            display_aspect_num,
            display_aspect_den,
        })
    }
}

impl PayloadCodec for VideoFrame {
    type Encoded = [u8; 24];
    const LEN: usize = 24;

    fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.epoch);
        put_u64(&mut bytes, 4, self.pts_90khz);
        put_u32(&mut bytes, 12, self.duration_90khz);
        put_u32(&mut bytes, 16, self.data_len);
        put_u16(&mut bytes, 20, self.picture_flags);
        bytes
    }

    /// Decodes and validates video-frame metadata.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid layout, reserved field, empty frame, zero
    /// duration, or unknown picture flag.
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if bytes[22..24] != [0, 0] {
            return Err(ProtocolError::ReservedPayload);
        }
        let result = Self {
            epoch: get_u32(bytes, 0),
            pts_90khz: get_u64(bytes, 4),
            duration_90khz: get_u32(bytes, 12),
            data_len: get_u32(bytes, 16),
            picture_flags: get_u16(bytes, 20),
        };
        if result.duration_90khz == 0
            || result.data_len == 0
            || result.picture_flags & !Self::ALL_FLAGS != 0
            || (result.picture_flags & Self::FORCED_DVD_OVERLAY != 0
                && result.picture_flags & Self::HAS_DVD_OVERLAY == 0)
        {
            return Err(ProtocolError::InvalidValue("video frame"));
        }
        Ok(result)
    }
}

/// Receiver credit stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CreditStream {
    Audio = 1,
    Video = 2,
}

/// Returned receiver capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Credit {
    pub stream: CreditStream,
    pub epoch: u32,
    pub units: u32,
}

impl Credit {
    pub const LEN: usize = 12;

    #[must_use]
    pub fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        bytes[0] = self.stream as u8;
        put_u32(&mut bytes, 4, self.epoch);
        put_u32(&mut bytes, 8, self.units);
        bytes
    }

    /// Decodes a returned receiver credit.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid layout, reserved field, stream, or zero
    /// credit grant.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if bytes[1..4] != [0, 0, 0] {
            return Err(ProtocolError::ReservedPayload);
        }
        let stream = match bytes[0] {
            1 => CreditStream::Audio,
            2 => CreditStream::Video,
            _ => return Err(ProtocolError::InvalidValue("credit stream")),
        };
        let units = get_u32(bytes, 8);
        if units == 0 {
            return Err(ProtocolError::InvalidValue("zero credit"));
        }
        Ok(Self {
            stream,
            epoch: get_u32(bytes, 4),
            units,
        })
    }
}

impl PayloadCodec for PresentationClock {
    type Encoded = [u8; 20];
    const LEN: usize = 20;

    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.epoch);
        put_u64(&mut bytes, 4, self.pts_90khz);
        put_u64(&mut bytes, 12, self.monotonic_ns);
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        Ok(Self {
            epoch: get_u32(bytes, 0),
            pts_90khz: get_u64(bytes, 4),
            monotonic_ns: get_u64(bytes, 12),
        })
    }
}

impl PayloadCodec for Clock {
    type Encoded = [u8; 32];
    const LEN: usize = 32;

    fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.epoch);
        put_u32(&mut bytes, 4, self.sample_rate);
        put_u64(&mut bytes, 8, self.rendered_frames);
        put_u64(&mut bytes, 16, self.monotonic_ns);
        put_u32(&mut bytes, 24, self.queued_frames);
        put_u32(&mut bytes, 28, self.underruns);
        bytes
    }

    /// Decodes an audio presentation-clock observation.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid layout or zero sample rate.
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        let sample_rate = get_u32(bytes, 4);
        if sample_rate == 0 {
            return Err(ProtocolError::InvalidValue("clock sample rate"));
        }
        Ok(Self {
            epoch: get_u32(bytes, 0),
            sample_rate,
            rendered_frames: get_u64(bytes, 8),
            monotonic_ns: get_u64(bytes, 16),
            queued_frames: get_u32(bytes, 24),
            underruns: get_u32(bytes, 28),
        })
    }
}

impl PayloadCodec for EndStream {
    type Encoded = [u8; 8];
    const LEN: usize = 8;

    fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.epoch);
        put_u16(&mut bytes, 4, self.reason as u16);
        bytes
    }

    /// Decodes a stream termination payload.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid layout, reserved field, or reason.
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if bytes[6..8] != [0, 0] {
            return Err(ProtocolError::ReservedPayload);
        }
        let reason = match get_u16(bytes, 4) {
            0 => EndReason::Complete,
            1 => EndReason::MediaRemoved,
            2 => EndReason::DecodeFailed,
            _ => return Err(ProtocolError::InvalidValue("end reason")),
        };
        Ok(Self {
            epoch: get_u32(bytes, 0),
            reason,
        })
    }
}

fn exact_len(bytes: &[u8], expected: usize) -> Result<(), ProtocolError> {
    if bytes.len() == expected {
        Ok(())
    } else {
        Err(ProtocolError::InvalidPayloadLength {
            expected,
            actual: bytes.len(),
        })
    }
}

fn get_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn get_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn get_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

impl PayloadCodec for dvd_p4_player_core::presentation::PauseState {
    type Encoded = [u8; 8];
    const LEN: usize = 8;
    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 8];
        put_u32(&mut bytes, 0, self.epoch);
        bytes[4] = u8::from(self.paused);
        bytes
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if get_u32(bytes, 0) == 0 || bytes[4] > 1 {
            return Err(ProtocolError::InvalidValue("pause state"));
        }
        if bytes[5..] != [0; 3] {
            return Err(ProtocolError::ReservedPayload);
        }
        Ok(Self {
            epoch: get_u32(bytes, 0),
            paused: bytes[4] == 1,
        })
    }
}

impl PayloadCodec for dvd_p4_player_core::presentation::AudioSelection {
    type Encoded = [u8; 2];
    const LEN: usize = 2;
    fn encode(self) -> Self::Encoded {
        self.track.to_le_bytes()
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, 2)?;
        let track = get_u16(bytes, 0);
        if track == 0 {
            return Err(ProtocolError::InvalidValue("audio track"));
        }
        Ok(Self { track })
    }
}
impl PayloadCodec for dvd_p4_player_core::presentation::AudioSelectionResult {
    type Encoded = [u8; 8];
    const LEN: usize = 8;
    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 8];
        put_u32(&mut bytes, 0, self.epoch);
        put_u16(&mut bytes, 4, self.track);
        bytes[6] = self.available;
        bytes[7] = u8::from(self.applied);
        bytes
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, 8)?;
        let value = Self {
            epoch: get_u32(bytes, 0),
            track: get_u16(bytes, 4),
            available: bytes[6],
            applied: bytes[7] == 1,
        };
        let valid_track = if value.available == 0 {
            value.track == 0
        } else {
            (1..=8).contains(&value.track) && value.available & (1 << (value.track - 1)) != 0
        };
        if value.epoch == 0 || !valid_track || bytes[7] > 1 {
            return Err(ProtocolError::InvalidValue("audio selection result"));
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_end_uses_exact_epoch_and_exclusive_sample_layout() {
        let bytes = [3, 0, 0, 0, 0x80, 0xbb, 0, 0, 0, 0, 0, 0];
        let end = AudioEnd {
            epoch: 3,
            end_sample: 48_000,
        };
        assert_eq!(end.encode(), bytes);
        assert_eq!(AudioEnd::decode(&bytes), Ok(end));
        assert!(AudioEnd::decode(&bytes[..11]).is_err());
        assert!(AudioEnd::decode(&[0; 13]).is_err());
        let header = FrameHeader {
            kind: FrameKind::AudioEnd,
            flags: FLAG_END,
            id: 0,
            payload_len: 12,
        };
        assert_eq!(FrameHeader::decode(&header.encode()), Ok(header));
        let mut invalid = header.encode();
        invalid[8] = 1;
        assert!(FrameHeader::decode(&invalid).is_err());
    }

    #[test]
    fn silent_audio_setup_has_independent_wire_bytes_and_no_pcm_format() {
        let bytes = [7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let silent = AudioSetup::Silent { epoch: 7 };
        assert_eq!(silent.encode(), bytes);
        assert_eq!(AudioSetup::decode(&bytes), Ok(silent));
        assert!(AudioConfig::decode(&bytes).is_err());
        for offset in 4..12 {
            let mut invalid = bytes;
            invalid[offset] = 1;
            assert!(AudioSetup::decode(&invalid).is_err());
        }
        assert!(AudioSetup::decode(&bytes[..11]).is_err());
    }

    #[test]
    fn no_audio_result_requires_both_zero_track_and_zero_map() {
        use dvd_p4_player_core::presentation::AudioSelectionResult;
        let bytes = [1, 0, 0, 0, 0, 0, 0, 1];
        let result = AudioSelectionResult::decode(&bytes).unwrap();
        assert_eq!((result.track, result.available), (0, 0));
        assert_eq!(result.encode(), bytes);
        for invalid in [[1, 0, 0, 0, 1, 0, 0, 1], [1, 0, 0, 0, 0, 0, 1, 1]] {
            assert!(AudioSelectionResult::decode(&invalid).is_err());
        }
    }

    #[test]
    fn pause_payload_and_header_are_independently_validated() {
        use dvd_p4_player_core::presentation::PauseState;
        let bytes = [7, 0, 0, 0, 1, 0, 0, 0];
        let value = PauseState {
            epoch: 7,
            paused: true,
        };
        assert_eq!(value.encode(), bytes);
        assert_eq!(PauseState::decode(&bytes), Ok(value));
        for (index, byte) in [(0, 0), (4, 2), (5, 1)] {
            let mut invalid = bytes;
            invalid[index] = byte;
            assert!(PauseState::decode(&invalid).is_err());
        }
        let mut header = [
            b'D', b'4', b'A', b'V', 0x52, 0, 1, 0, 1, 0, 0, 0, 8, 0, 0, 0,
        ];
        assert_eq!(
            FrameHeader::decode(&header).unwrap().kind,
            FrameKind::SetPaused
        );
        header[8] = 0;
        assert!(FrameHeader::decode(&header).is_err());
        header[4] = 0x53;
        assert_eq!(
            FrameHeader::decode(&header).unwrap().kind,
            FrameKind::PauseState
        );
    }

    #[test]
    fn header_has_independent_layout() {
        let literal = [
            b'D', b'4', b'A', b'V', 0x31, 0, 1, 0, 0x78, 0x56, 0x34, 0x12, 24, 0, 0, 0,
        ];
        let expected = FrameHeader {
            kind: FrameKind::VideoFrame,
            flags: FLAG_END,
            id: 0x1234_5678,
            payload_len: 24,
        };
        assert_eq!(FrameHeader::decode(&literal), Ok(expected));
        assert_eq!(expected.encode(), literal);
    }

    #[test]
    fn chapter_headers_require_request_ids_and_zero_padding() {
        let mut command = [
            b'D', b'4', b'A', b'V', 0x50, 0, 1, 0, 5, 0, 0, 0, 4, 0, 0, 0,
        ];
        assert_eq!(FrameHeader::decode(&command).unwrap().id, 5);
        command[8] = 0;
        assert!(matches!(
            FrameHeader::decode(&command),
            Err(ProtocolError::InvalidIdentifier { .. })
        ));
        command[4] = 0x51;
        command[12] = 12;
        assert_eq!(FrameHeader::decode(&command).unwrap().id, 0);
        command[5] = 2;
        assert_eq!(
            FrameHeader::decode(&command),
            Err(ProtocolError::ReservedHeader)
        );
        let literal = [1, 0, 0, 0, 1, 0, 1, 0, 21, 0, 1, 0];
        for (index, value) in [(0, 0), (6, 22), (10, 2), (11, 1)] {
            let mut invalid = literal;
            invalid[index] = value;
            assert!(SelectionResult::decode(&invalid).is_err());
        }
    }

    #[test]
    fn incremental_decoder_accepts_every_one_byte_partition() {
        let payload = Capabilities::M3.encode();
        let header = FrameHeader {
            kind: FrameKind::Hello,
            flags: FLAG_END,
            id: 0,
            payload_len: u32::try_from(payload.len()).unwrap(),
        }
        .encode();
        let mut wire = [0_u8; HEADER_LEN + Capabilities::LEN];
        wire[..HEADER_LEN].copy_from_slice(&header);
        wire[HEADER_LEN..].copy_from_slice(&payload);
        let mut scratch = [0_u8; MAX_FRAME_PAYLOAD as usize];
        let mut decoder = FrameDecoder::new(&mut scratch);
        for (index, byte) in wire.iter().enumerate() {
            let progress = decoder.push(core::slice::from_ref(byte));
            assert_eq!(progress.consumed, 1);
            if index + 1 == wire.len() {
                assert_eq!(
                    progress.status,
                    DecodeStatus::Frame(Frame {
                        header: FrameHeader::decode(&header).unwrap(),
                        payload: &payload,
                    })
                );
            } else {
                assert_eq!(progress.status, DecodeStatus::NeedInput);
            }
        }
    }

    #[test]
    fn reset_lifts_the_fault_and_realigns_to_the_next_header() {
        let mut scratch = [0_u8; MAX_FRAME_PAYLOAD as usize];
        let mut decoder = FrameDecoder::new(&mut scratch);
        let mut garbage = MAGIC.to_vec();
        garbage.extend_from_slice(&[0xff; HEADER_LEN - MAGIC.len()]);
        let progress = decoder.push(&garbage);
        assert!(matches!(progress.status, DecodeStatus::Error(_)));
        assert_eq!(
            decoder.push(&[0]).status,
            DecodeStatus::Error(ProtocolError::Faulted)
        );
        decoder.reset();

        let payload = Capabilities::M3.encode();
        let header = FrameHeader {
            kind: FrameKind::Hello,
            flags: FLAG_END,
            id: 0,
            payload_len: u32::try_from(payload.len()).unwrap(),
        }
        .encode();
        let mut wire = header.to_vec();
        wire.extend_from_slice(&payload);
        assert_eq!(
            decoder.push(&wire).status,
            DecodeStatus::Frame(Frame {
                header: FrameHeader::decode(&header).unwrap(),
                payload: &payload,
            })
        );
    }

    #[test]
    fn complete_m3_capabilities_have_stable_layout() {
        let literal = [
            0x00, 0x40, 0, 0, 0x00, 0x00, 0x02, 0, 0x0f, 0, 0, 0, 0x00, 0x77, 0x01, 0, 35, 0, 0xd0,
            2, 0x40, 2, 1, 0, 1, 0, 1, 0, 0, 0, 0, 0,
        ];
        assert_eq!(Capabilities::decode(&literal), Ok(Capabilities::M3));
        assert_eq!(Capabilities::M3.encode(), literal);
    }

    #[test]
    fn six_channel_formats_use_the_first_reserved_capability_byte() {
        let value = Capabilities {
            surround_formats: 0b1011,
            ..Capabilities::M3
        };
        let encoded = value.encode();
        assert_eq!(encoded[28..32], [0b1011, 0, 0, 0]);
        assert_eq!(Capabilities::decode(&encoded), Ok(value));
        assert!(value.supports_surround(48_000, 16));
        assert!(value.supports_surround(48_000, 24));
        assert!(!value.supports_surround(96_000, 16));
        assert!(value.supports_surround(96_000, 24));
        let mut invalid = encoded;
        invalid[28] = 0x10;
        assert!(Capabilities::decode(&invalid).is_err());
    }

    #[test]
    fn initial_audio_track_is_bounded_and_has_independent_wire_bytes() {
        let mut bytes = Capabilities::M3.encode();
        bytes[22..24].copy_from_slice(&[3, 0]);
        assert_eq!(Capabilities::decode(&bytes).unwrap().audio_track, 3);
        for track in [0_u16, 9, 256] {
            bytes[22..24].copy_from_slice(&track.to_le_bytes());
            assert_eq!(
                Capabilities::decode(&bytes),
                Err(ProtocolError::InvalidValue("initial audio track"))
            );
        }
    }

    #[test]
    fn chapter_selection_has_independent_wire_bytes() {
        let selection = ChapterSelection {
            title: 2,
            chapter: 9,
        };
        assert_eq!(selection.encode(), [2, 0, 9, 0]);
        assert_eq!(ChapterSelection::decode(&[2, 0, 9, 0]), Ok(selection));
        assert!(ChapterSelection::decode(&[0, 0, 9, 0]).is_err());
        assert!(ChapterSelection::decode(&[2, 0, 0, 0]).is_err());
        for n in 0..4 {
            assert!(ChapterSelection::decode(&[2, 0, 9, 0][..n]).is_err());
        }
        let literal = [7, 0, 0, 0, 2, 0, 9, 0, 21, 0, 1, 0];
        let result = SelectionResult {
            epoch: 7,
            selection,
            chapters: 21,
            applied: true,
        };
        assert_eq!(SelectionResult::decode(&literal), Ok(result));
        assert_eq!(result.encode(), literal);
        let menu = SelectionResult {
            chapters: 0,
            ..result
        };
        assert_eq!(SelectionResult::decode(&menu.encode()), Ok(menu));
        for n in 0..12 {
            assert!(SelectionResult::decode(&literal[..n]).is_err());
        }
    }

    #[test]
    fn canonical_audio_data_checks_exact_sample_count() {
        let config = AudioConfig {
            epoch: 7,
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        };
        let samples = [1, 0, 2, 0, 3, 0, 4, 0];
        let mut payload = [0; 32];
        assert_eq!(
            encode_audio_data(config, 90_000, 48_000, 2, &samples, &mut payload),
            Ok(payload.len())
        );
        assert_eq!(
            decode_audio_data(config, &payload),
            Ok(AudioData {
                epoch: 7,
                pts_90khz: 90_000,
                first_sample: 48_000,
                frames: 2,
                samples_le: &samples,
            })
        );
        payload[20] = 3;
        assert_eq!(
            decode_audio_data(config, &payload),
            Err(ProtocolError::InvalidPayloadLength {
                expected: 36,
                actual: 32,
            })
        );
    }

    #[test]
    fn audio_config_accepts_dvd_pcm_and_cd_pcm_shapes() {
        for config in [
            AudioConfig {
                epoch: 1,
                sample_rate: 44_100,
                channels: 2,
                format: SampleFormat::Signed16LittleEndian,
            },
            AudioConfig {
                epoch: 2,
                sample_rate: 48_000,
                channels: 6,
                format: SampleFormat::Signed24LittleEndian,
            },
            AudioConfig {
                epoch: 3,
                sample_rate: 96_000,
                channels: 2,
                format: SampleFormat::Signed24LittleEndian,
            },
            AudioConfig {
                epoch: 4,
                sample_rate: 48_000,
                channels: 8,
                format: SampleFormat::Signed16LittleEndian,
            },
        ] {
            assert_eq!(AudioConfig::decode(&config.encode()), Ok(config));
        }
        let config = AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        };
        for (offset, value) in [(4, 0), (8, 0), (8, 9), (9, 3), (10, 1)] {
            let mut bytes = config.encode();
            bytes[offset] = value;
            assert!(AudioConfig::decode(&bytes).is_err());
        }
    }

    #[test]
    fn audio_data_uses_configured_sample_frame_width() {
        let config = AudioConfig {
            epoch: 9,
            sample_rate: 48_000,
            channels: 6,
            format: SampleFormat::Signed24LittleEndian,
        };
        let samples = [0x55; 36];
        let mut payload = [0; 60];
        assert_eq!(
            encode_audio_data(config, 90_000, 48_000, 2, &samples, &mut payload),
            Ok(payload.len())
        );
        assert_eq!(
            decode_audio_data(config, &payload).unwrap().samples_le,
            samples
        );
        assert!(
            decode_audio_data(
                AudioConfig {
                    channels: 2,
                    ..config
                },
                &payload
            )
            .is_err()
        );
        assert!(encode_audio_data(config, 90_000, 48_000, 3, &samples, &mut payload).is_err());
    }

    #[test]
    fn video_layout_and_frame_metadata_are_bounded() {
        let config = VideoConfig {
            epoch: 9,
            width: 720,
            height: 480,
            pixel_format: PixelFormat::Yuv420Planar,
            range: VideoRange::Limited,
            matrix: ColourMatrix::Bt601,
            frame_rate_num: 30_000,
            frame_rate_den: 1_001,
            display_aspect_num: 4,
            display_aspect_den: 3,
        };
        for (matrix, wire) in [
            (ColourMatrix::Bt601, 1),
            (ColourMatrix::Bt709, 2),
            (ColourMatrix::Fcc, 4),
            (ColourMatrix::Smpte240M, 7),
        ] {
            let config = VideoConfig { matrix, ..config };
            let encoded = config.encode();
            assert_eq!(encoded[10], wire);
            assert_eq!(VideoConfig::decode(&encoded), Ok(config));
        }
        let mut unknown = config.encode();
        unknown[10] = 255;
        assert!(VideoConfig::decode(&unknown).is_err());
        assert_eq!(config.frame_bytes(), Ok(518_400));

        let frame = VideoFrame {
            epoch: 9,
            pts_90khz: 180_000,
            duration_90khz: 3_003,
            data_len: 518_400,
            picture_flags: VideoFrame::PROGRESSIVE_FRAME,
        };
        assert_eq!(VideoFrame::decode(&frame.encode()), Ok(frame));
    }

    #[test]
    fn overlay_flags_require_pixels_for_forced_display() {
        let mut bytes = [0; 24];
        bytes[0] = 1;
        bytes[12] = 1;
        bytes[16] = 6;
        bytes[20] = 0x10;
        assert!(VideoFrame::decode(&bytes).is_err());
        bytes[20] = 0x18;
        assert_eq!(
            VideoFrame::decode(&bytes).unwrap().picture_flags,
            VideoFrame::HAS_DVD_OVERLAY | VideoFrame::FORCED_DVD_OVERLAY
        );
        let header = [
            b'D', b'4', b'A', b'V', 0x33, 0, 1, 0, 1, 0, 0, 0, 8, 0, 0, 0,
        ];
        assert_eq!(
            FrameHeader::decode(&header).unwrap().kind,
            FrameKind::OverlayData
        );
    }

    #[test]
    fn credits_clock_and_end_round_trip_without_reserved_bits() {
        let credit = Credit {
            stream: CreditStream::Audio,
            epoch: 4,
            units: 960,
        };
        assert_eq!(Credit::decode(&credit.encode()), Ok(credit));
        let video = PresentationClock {
            epoch: 3,
            pts_90khz: 90000,
            monotonic_ns: 123_456,
        };
        assert_eq!(PresentationClock::decode(&video.encode()), Ok(video));
        assert!(PresentationClock::decode(&video.encode()[..19]).is_err());
        assert!(PresentationClock::decode(&[0; 21]).is_err());
        let clock = Clock {
            epoch: 4,
            sample_rate: 48_000,
            rendered_frames: 96_000,
            monotonic_ns: 2_000_000_000,
            queued_frames: 4_800,
            underruns: 1,
        };
        assert_eq!(Clock::decode(&clock.encode()), Ok(clock));
        let end = EndStream {
            epoch: 4,
            reason: EndReason::Complete,
        };
        assert_eq!(EndStream::decode(&end.encode()), Ok(end));
    }
}

pub mod captions;

impl PayloadCodec for dvd_p4_player_core::presentation::SeekPosition {
    type Encoded = [u8; 16];
    const LEN: usize = 16;
    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 16];
        put_u32(&mut bytes, 0, self.epoch);
        put_u64(&mut bytes, 8, self.tick_720khz);
        bytes
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if get_u32(bytes, 0) == 0 {
            return Err(ProtocolError::InvalidValue("seek epoch"));
        }
        if bytes[4..8] != [0; 4] {
            return Err(ProtocolError::ReservedPayload);
        }
        Ok(Self {
            epoch: get_u32(bytes, 0),
            tick_720khz: get_u64(bytes, 8),
        })
    }
}

#[cfg(test)]
mod seek_wire_tests {
    use super::*;
    use dvd_p4_player_core::presentation::SeekPosition;
    #[test]
    fn literal_seek_payload_and_identifiers() {
        let bytes = [2, 0, 0, 0, 0, 0, 0, 0, 0x81, 0xfc, 0x0a, 0, 0, 0, 0, 0];
        let position = SeekPosition {
            epoch: 2,
            tick_720khz: 720_001,
        };
        assert_eq!(position.encode(), bytes);
        assert_eq!(SeekPosition::decode(&bytes).unwrap(), position);
        for at in [0, 4] {
            let mut bad = bytes;
            bad[at] = u8::from(at != 0);
            assert!(SeekPosition::decode(&bad).is_err());
        }
        assert!(SeekPosition::decode(&bytes[..15]).is_err());
        for kind in [0x56, 0x57] {
            let mut header = [
                b'D', b'4', b'A', b'V', kind, 0, 1, 0, 1, 0, 0, 0, 16, 0, 0, 0,
            ];
            assert!(FrameHeader::decode(&header).is_ok());
            header[8] = 0;
            assert!(FrameHeader::decode(&header).is_err());
        }
    }
}

impl PayloadCodec for dvd_p4_player_core::presentation::SubtitleSelection {
    type Encoded = [u8; 2];
    const LEN: usize = 2;
    fn encode(self) -> Self::Encoded {
        self.track.to_le_bytes()
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        let track = get_u16(bytes, 0);
        if !(1..=32).contains(&track) {
            return Err(ProtocolError::InvalidValue("subtitle track"));
        }
        Ok(Self { track })
    }
}
impl PayloadCodec for dvd_p4_player_core::presentation::SubtitleSelectionResult {
    type Encoded = [u8; 16];
    const LEN: usize = 16;
    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 16];
        put_u32(&mut bytes, 0, self.epoch);
        put_u16(&mut bytes, 4, self.track);
        bytes[6] = u8::from(self.applied);
        put_u32(&mut bytes, 8, self.available);
        bytes
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        let epoch = get_u32(bytes, 0);
        let track = get_u16(bytes, 4);
        let available = get_u32(bytes, 8);
        if epoch == 0
            || track > 32
            || bytes[6] > 1
            || (track == 0 && available != 0)
            || (track != 0 && available & (1 << (track - 1)) == 0)
        {
            return Err(ProtocolError::InvalidValue("subtitle selection result"));
        }
        if bytes[7] != 0 || bytes[12..] != [0; 4] {
            return Err(ProtocolError::ReservedPayload);
        }
        Ok(Self {
            epoch,
            track,
            available,
            applied: bytes[6] == 1,
        })
    }
}

#[cfg(test)]
mod subtitle_selection_wire_tests {
    use super::*;
    use dvd_p4_player_core::presentation::{SubtitleSelection, SubtitleSelectionResult};
    #[test]
    fn literal_subtitle_track_and_mask_validation() {
        assert_eq!(SubtitleSelection::decode(&[32, 0]).unwrap().track, 32);
        for track in [0, 33, 255] {
            assert!(SubtitleSelection::decode(&[track, 0]).is_err());
        }
        let bytes = [2, 0, 0, 0, 32, 0, 1, 0, 0, 0, 0, 128, 0, 0, 0, 0];
        let state = SubtitleSelectionResult {
            epoch: 2,
            track: 32,
            available: 0x8000_0000,
            applied: true,
        };
        assert_eq!(state.encode(), bytes);
        assert_eq!(SubtitleSelectionResult::decode(&bytes).unwrap(), state);
        for offset in [7, 12] {
            let mut malformed = bytes;
            malformed[offset] = 1;
            assert!(SubtitleSelectionResult::decode(&malformed).is_err());
        }
        let mut missing = bytes;
        missing[11] = 0;
        assert!(SubtitleSelectionResult::decode(&missing).is_err());
        let empty = [1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(SubtitleSelectionResult::decode(&empty).unwrap().track, 0);
    }
}

impl PayloadCodec for dvd_p4_player_core::presentation::OverlayState {
    type Encoded = [u8; 8];
    const LEN: usize = 8;
    fn encode(self) -> Self::Encoded {
        let mut bytes = [0; 8];
        put_u32(&mut bytes, 0, self.epoch);
        bytes[4] = self.captions.number();
        bytes[5] = u8::from(self.subtitles);
        bytes
    }
    fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        use dvd_p4_player_core::presentation::CaptionChannel;
        exact_len(bytes, Self::LEN)?;
        let captions = CaptionChannel::from_number(bytes[4])
            .ok_or(ProtocolError::InvalidValue("caption channel"))?;
        if get_u32(bytes, 0) == 0 || bytes[5] > 1 {
            return Err(ProtocolError::InvalidValue("overlay state"));
        }
        if bytes[6..] != [0; 2] {
            return Err(ProtocolError::ReservedPayload);
        }
        Ok(Self {
            epoch: get_u32(bytes, 0),
            captions,
            subtitles: bytes[5] != 0,
        })
    }
}

#[cfg(test)]
mod overlay_state_tests {
    use super::*;
    use dvd_p4_player_core::presentation::OverlayState;
    #[test]
    fn overlay_wire_values_and_request_identifiers() {
        let bytes = [9, 0, 0, 0, 4, 1, 0, 0];
        let state = OverlayState::decode(&bytes).unwrap();
        assert_eq!(state.epoch, 9);
        assert_eq!(state.captions.number(), 4);
        assert!(state.subtitles);
        assert_eq!(state.encode(), bytes);
        for (index, value) in [(0, 0), (4, 5), (5, 2), (6, 1), (7, 1)] {
            let mut bad = bytes;
            bad[index] = value;
            assert!(OverlayState::decode(&bad).is_err());
        }
        assert!(OverlayState::decode(&bytes[..7]).is_err());
        let mut header = *b"D4AV\x5a\x00\x01\x00\x01\x00\x00\x00\x08\x00\x00\x00";
        assert_eq!(
            FrameHeader::decode(&header).unwrap().kind,
            FrameKind::SetOverlayState
        );
        header[8] = 0;
        assert!(FrameHeader::decode(&header).is_err());
        header[4] = 0x5b;
        assert_eq!(
            FrameHeader::decode(&header).unwrap().kind,
            FrameKind::OverlayState
        );
    }
}
