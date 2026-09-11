#![no_std]
#![doc = "Version-2 DVD-P4 host companion framing and A/V payload codecs."]

#[cfg(test)]
extern crate std;

pub use dvd_p4_mmc::wire::{
    ERROR_PREFIX_LEN, ErrorCode, MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES, MAX_MMC_TRANSFER,
    WireError as MmcWireError, WireMmcData, WireMmcRequest,
    decode_completion as decode_mmc_completion, decode_data as decode_mmc_data, decode_error,
    encode_completion as encode_mmc_completion, encode_data as encode_mmc_data, encode_error,
};

/// Fixed frame-header size.
pub const HEADER_LEN: usize = 16;
/// Protocol version used by the unified playback session.
pub const VERSION: u8 = 2;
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
    /// Complete M3 feature set.
    pub const M3: u32 = MMC | AUDIO | VIDEO | CLOCK;
}

/// Version-2 message kind.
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
    VideoConfig = 0x30,
    VideoFrame = 0x31,
    VideoData = 0x32,
    Credit = 0x40,
    Clock = 0x41,
    EndStream = 0x42,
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
            0x30 => Ok(Self::VideoConfig),
            0x31 => Ok(Self::VideoFrame),
            0x32 => Ok(Self::VideoData),
            0x40 => Ok(Self::Credit),
            0x41 => Ok(Self::Clock),
            0x42 => Ok(Self::EndStream),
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

/// Fully assembled borrowed version-2 frame.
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
        bytes[4] = VERSION;
        bytes[5] = self.kind as u8;
        bytes[6..8].copy_from_slice(&self.flags.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.id.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.payload_len.to_le_bytes());
        bytes
    }

    /// Decodes and validates magic, version, kind, flags, identifier class,
    /// and bounded payload length.
    ///
    /// # Errors
    ///
    /// Returns a stable framing error for the first invalid field.
    pub fn decode(bytes: &[u8; HEADER_LEN]) -> Result<Self, ProtocolError> {
        if bytes[..4] != MAGIC {
            return Err(ProtocolError::BadMagic);
        }
        if bytes[4] != VERSION {
            return Err(ProtocolError::UnsupportedVersion(bytes[4]));
        }
        let kind = FrameKind::try_from(bytes[5]).map_err(ProtocolError::UnknownKind)?;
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
        );
        let requires_zero = !requires_id && kind != FrameKind::Error;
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
    UnsupportedVersion(u8),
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
    pub start: StartPosition,
}

/// How a [`StartPosition`] is measured.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum StartUnit {
    /// 2048-byte sectors from the start of the first-title VOB set.
    Sectors = 0,
    /// Thousandths of the first-title VOB set.
    PerMille = 1,
}

/// Position in the first-title VOB set at which playback starts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StartPosition {
    pub position: u32,
    pub unit: StartUnit,
}

impl StartPosition {
    /// The start of the title.
    pub const BEGINNING: Self = Self {
        position: 0,
        unit: StartUnit::Sectors,
    };
}

impl Capabilities {
    pub const LEN: usize = 32;
    /// Minimum complete M3 capability set.
    pub const M3: Self = Self {
        max_frame_payload: MAX_FRAME_PAYLOAD,
        max_mmc_transfer: MAX_MMC_TRANSFER,
        features: features::M3,
        audio_credit_frames: 96_000,
        video_credit_frames: 35,
        max_video_width: 720,
        max_video_height: 576,
        start: StartPosition::BEGINNING,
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
        put_u32(&mut bytes, 24, self.start.position);
        bytes[28] = self.start.unit as u8;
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
        if bytes[22..24] != [0, 0] || bytes[29..32] != [0, 0, 0] {
            return Err(ProtocolError::ReservedPayload);
        }
        let unit = match bytes[28] {
            0 => StartUnit::Sectors,
            1 => StartUnit::PerMille,
            _ => return Err(ProtocolError::InvalidValue("start unit")),
        };
        let start = StartPosition {
            position: get_u32(bytes, 24),
            unit,
        };
        if unit == StartUnit::PerMille && start.position > 1_000 {
            return Err(ProtocolError::InvalidValue("start position"));
        }
        let result = Self {
            max_frame_payload: get_u32(bytes, 0),
            max_mmc_transfer: get_u32(bytes, 4),
            features: get_u32(bytes, 8),
            audio_credit_frames: get_u32(bytes, 12),
            video_credit_frames: get_u16(bytes, 16),
            max_video_width: get_u16(bytes, 18),
            max_video_height: get_u16(bytes, 20),
            start,
        };
        if result.max_frame_payload == 0
            || result.max_frame_payload > MAX_FRAME_PAYLOAD
            || result.max_mmc_transfer > MAX_MMC_TRANSFER
        {
            return Err(ProtocolError::InvalidValue("capability limit"));
        }
        Ok(result)
    }
}

/// Canonical audio sample encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum SampleFormat {
    Signed16LittleEndian = 1,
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
    pub const LEN: usize = 12;

    #[must_use]
    pub fn encode(self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        put_u32(&mut bytes, 0, self.epoch);
        put_u32(&mut bytes, 4, self.sample_rate);
        bytes[8] = self.channels;
        bytes[9] = self.format as u8;
        bytes
    }

    /// Decodes the canonical MVP audio configuration.
    ///
    /// # Errors
    ///
    /// Returns an error unless the payload describes 48 kHz stereo S16LE.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        exact_len(bytes, Self::LEN)?;
        if bytes[10..12] != [0, 0] {
            return Err(ProtocolError::ReservedPayload);
        }
        if get_u32(bytes, 4) != 48_000 || bytes[8] != 2 || bytes[9] != 1 {
            return Err(ProtocolError::InvalidValue("audio format"));
        }
        Ok(Self {
            epoch: get_u32(bytes, 0),
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        })
    }
}

/// Metadata and samples from one complete `AUDIO_DATA` payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioData<'a> {
    pub epoch: u32,
    pub pts_90khz: u64,
    pub first_sample: u64,
    pub frames: u32,
    pub samples_le: &'a [u8],
}

impl AudioData<'_> {
    pub const PREFIX_LEN: usize = 24;
}

/// Encodes one canonical PCM packet.
///
/// # Errors
///
/// Returns an error for an empty or inconsistent sample count, arithmetic
/// overflow, a packet larger than the wire limit, or insufficient output space.
pub fn encode_audio_data(
    epoch: u32,
    pts_90khz: u64,
    first_sample: u64,
    frames: u32,
    samples_le: &[u8],
    dst: &mut [u8],
) -> Result<usize, ProtocolError> {
    let sample_bytes = usize::try_from(frames)
        .ok()
        .and_then(|value| value.checked_mul(4))
        .ok_or(ProtocolError::LengthOverflow)?;
    if frames == 0 || sample_bytes != samples_le.len() {
        return Err(ProtocolError::InvalidValue("audio sample length"));
    }
    let required = AudioData::PREFIX_LEN
        .checked_add(sample_bytes)
        .ok_or(ProtocolError::LengthOverflow)?;
    if required > MAX_FRAME_PAYLOAD as usize || dst.len() < required {
        return Err(ProtocolError::InvalidPayloadLength {
            expected: required,
            actual: dst.len(),
        });
    }
    put_u32(dst, 0, epoch);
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
/// Returns an error when the prefix or exact stereo sample payload is invalid.
pub fn decode_audio_data(bytes: &[u8]) -> Result<AudioData<'_>, ProtocolError> {
    if bytes.len() < AudioData::PREFIX_LEN {
        return Err(ProtocolError::InvalidPayloadLength {
            expected: AudioData::PREFIX_LEN,
            actual: bytes.len(),
        });
    }
    let frames = get_u32(bytes, 20);
    let sample_bytes = usize::try_from(frames)
        .ok()
        .and_then(|value| value.checked_mul(4))
        .ok_or(ProtocolError::LengthOverflow)?;
    let expected = AudioData::PREFIX_LEN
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

impl VideoConfig {
    pub const LEN: usize = 24;

    #[must_use]
    pub fn encode(self) -> [u8; Self::LEN] {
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
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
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
            || bytes[8..11] != [1, 1, 1]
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
            matrix: ColourMatrix::Bt601,
            frame_rate_num: numerator,
            frame_rate_den: denominator,
            display_aspect_num,
            display_aspect_den,
        })
    }

    /// Packed visible Y, Cb, Cr byte count.
    ///
    /// # Errors
    ///
    /// Returns an error if the configured dimensions overflow the byte count.
    pub fn frame_bytes(self) -> Result<u32, ProtocolError> {
        u32::from(self.width)
            .checked_mul(u32::from(self.height))
            .and_then(|luma| luma.checked_add(luma / 2))
            .ok_or(ProtocolError::LengthOverflow)
    }
}

/// Metadata beginning one credited video frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoFrame {
    pub epoch: u32,
    pub pts_90khz: u64,
    pub duration_90khz: u32,
    pub data_len: u32,
    pub picture_flags: u16,
}

impl VideoFrame {
    pub const LEN: usize = 24;
    pub const TOP_FIELD_FIRST: u16 = 1 << 0;
    pub const REPEAT_FIRST_FIELD: u16 = 1 << 1;
    pub const PROGRESSIVE_FRAME: u16 = 1 << 2;
    const ALL_FLAGS: u16 =
        Self::TOP_FIELD_FIRST | Self::REPEAT_FIRST_FIELD | Self::PROGRESSIVE_FRAME;

    #[must_use]
    pub fn encode(self) -> [u8; Self::LEN] {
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
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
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

/// Audio presentation-clock observation returned by the host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Clock {
    pub epoch: u32,
    pub sample_rate: u32,
    pub rendered_frames: u64,
    pub monotonic_ns: u64,
    pub queued_frames: u32,
    pub underruns: u32,
}

impl Clock {
    pub const LEN: usize = 32;

    #[must_use]
    pub fn encode(self) -> [u8; Self::LEN] {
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
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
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

/// End-of-stream reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum EndReason {
    Complete = 0,
    MediaRemoved = 1,
    DecodeFailed = 2,
}

/// Stream termination payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndStream {
    pub epoch: u32,
    pub reason: EndReason,
}

impl EndStream {
    pub const LEN: usize = 8;

    #[must_use]
    pub fn encode(self) -> [u8; Self::LEN] {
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
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_has_independent_version_two_layout() {
        let literal = [
            b'D', b'4', b'A', b'V', 2, 0x31, 1, 0, 0x78, 0x56, 0x34, 0x12, 24, 0, 0, 0,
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
            2, 0x40, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(Capabilities::decode(&literal), Ok(Capabilities::M3));
        assert_eq!(Capabilities::M3.encode(), literal);
    }

    #[test]
    fn start_position_round_trips_and_is_bounded() {
        let halfway = Capabilities {
            start: StartPosition {
                position: 500,
                unit: StartUnit::PerMille,
            },
            ..Capabilities::M3
        };
        let mut encoded = halfway.encode();
        assert_eq!(&encoded[24..32], &[0xf4, 0x01, 0, 0, 1, 0, 0, 0]);
        assert_eq!(Capabilities::decode(&encoded), Ok(halfway));

        encoded[24] = 0xe9;
        encoded[25] = 0x03;
        assert_eq!(
            Capabilities::decode(&encoded),
            Err(ProtocolError::InvalidValue("start position"))
        );
        encoded[28] = 2;
        assert_eq!(
            Capabilities::decode(&encoded),
            Err(ProtocolError::InvalidValue("start unit"))
        );
        encoded[28] = 0;
        encoded[30] = 1;
        assert_eq!(
            Capabilities::decode(&encoded),
            Err(ProtocolError::ReservedPayload)
        );
    }

    #[test]
    fn canonical_audio_data_checks_exact_sample_count() {
        let samples = [1, 0, 2, 0, 3, 0, 4, 0];
        let mut payload = [0; 32];
        assert_eq!(
            encode_audio_data(7, 90_000, 48_000, 2, &samples, &mut payload),
            Ok(payload.len())
        );
        assert_eq!(
            decode_audio_data(&payload),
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
            decode_audio_data(&payload),
            Err(ProtocolError::InvalidPayloadLength {
                expected: 36,
                actual: 32,
            })
        );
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
        assert_eq!(VideoConfig::decode(&config.encode()), Ok(config));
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
    fn credits_clock_and_end_round_trip_without_reserved_bits() {
        let credit = Credit {
            stream: CreditStream::Audio,
            epoch: 4,
            units: 960,
        };
        assert_eq!(Credit::decode(&credit.encode()), Ok(credit));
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
