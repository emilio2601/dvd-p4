#![no_std]
#![forbid(unsafe_code)]

//! Allocation-free scalar MPEG-1 Layer II decoding. See `docs/AUDIO_FORMATS.md`.
//! The caller supplies complete elementary-stream frames and all storage.

mod allocation;
mod bits;
mod decoder;
mod synthesis;
#[allow(
    clippy::unreadable_literal,
    clippy::excessive_precision,
    clippy::approx_constant
)]
mod numeric {
    include!(concat!(env!("OUT_DIR"), "/numeric.rs"));
}
#[cfg(feature = "profile")]
pub use decoder::DecodeProfile;
pub use decoder::{DecodeError, DecodedFrame, Decoder, Workspace};

/// Fixed PCM sample-frame count of a Layer II frame.
pub const SAMPLES_PER_FRAME: usize = 1152;
/// Maximum supported channel count.
pub const MAX_CHANNELS: usize = 2;
/// Largest indexed MPEG-1 Layer II frame, including one padding byte.
pub const MAX_FRAME_LEN: usize = 1729;
/// Number of bytes in a frame header.
pub const HEADER_LEN: usize = 4;

/// Channel interpretation from the header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChannelMode {
    Stereo,
    JointStereo,
    DualChannel,
    Mono,
}

impl ChannelMode {
    /// Number of PCM values in one sample frame.
    #[must_use]
    pub const fn channels(self) -> usize {
        if matches!(self, Self::Mono) { 1 } else { 2 }
    }
}

/// Frame boundary and channel metadata. Audio syntax is not yet checked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    pub sample_rate_hz: u32,
    pub bit_rate_bps: u32,
    pub frame_len: usize,
    pub mode: ChannelMode,
    /// Joint-stereo boundary code; ignored by other modes.
    pub mode_extension: u8,
    pub has_crc: bool,
    pub padding: bool,
}

/// Header and boundary failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Truncated { required: usize, actual: usize },
    InvalidSyncword,
    UnsupportedVersion { code: u8 },
    UnsupportedLayer { code: u8 },
    FreeFormat,
    ReservedBitrate,
    ReservedSampleRate,
    InvalidBitrateMode,
    ReservedEmphasis,
    UnsupportedEmphasis { code: u8 },
}

impl FrameHeader {
    /// Read an MPEG-1 Layer II header without consuming the frame body.
    ///
    /// # Errors
    /// Returns a typed error for incomplete, reserved, or unsupported fields.
    pub fn parse(input: &[u8]) -> Result<Self, Error> {
        let bytes = input.get(..4).ok_or(Error::Truncated {
            required: 4,
            actual: input.len(),
        })?;
        if bytes[0] != 0xff || bytes[1] & 0xe0 != 0xe0 {
            return Err(Error::InvalidSyncword);
        }
        let version = (bytes[1] >> 3) & 3;
        if version != 3 {
            return Err(Error::UnsupportedVersion { code: version });
        }
        let layer = (bytes[1] >> 1) & 3;
        if layer != 2 {
            return Err(Error::UnsupportedLayer { code: layer });
        }
        // ISO/IEC 11172-3:1993, 2.4.2.3. Indexed rates in kbit/s.
        let rate = match bytes[2] >> 4 {
            0 => return Err(Error::FreeFormat),
            1 => 32,
            2 => 48,
            3 => 56,
            4 => 64,
            5 => 80,
            6 => 96,
            7 => 112,
            8 => 128,
            9 => 160,
            10 => 192,
            11 => 224,
            12 => 256,
            13 => 320,
            14 => 384,
            _ => return Err(Error::ReservedBitrate),
        };
        let sample_rate_hz = match (bytes[2] >> 2) & 3 {
            0 => 44_100,
            1 => 48_000,
            2 => 32_000,
            _ => return Err(Error::ReservedSampleRate),
        };
        let mode = match bytes[3] >> 6 {
            0 => ChannelMode::Stereo,
            1 => ChannelMode::JointStereo,
            2 => ChannelMode::DualChannel,
            _ => ChannelMode::Mono,
        };
        if (mode == ChannelMode::Mono && rate > 192)
            || (mode != ChannelMode::Mono && matches!(rate, 32 | 48 | 56 | 80))
        {
            return Err(Error::InvalidBitrateMode);
        }
        match bytes[3] & 3 {
            0 => {}
            2 => return Err(Error::ReservedEmphasis),
            code => return Err(Error::UnsupportedEmphasis { code }),
        }
        let padding = bytes[2] & 2 != 0;
        let bit_rate_bps = rate * 1000;
        let frame_len = (144 * bit_rate_bps / sample_rate_hz) as usize + usize::from(padding);
        Ok(Self {
            sample_rate_hz,
            bit_rate_bps,
            frame_len,
            mode,
            mode_extension: (bytes[3] >> 4) & 3,
            has_crc: bytes[1] & 1 == 0,
            padding,
        })
    }
}

/// One borrowed frame. CRC and audio data remain unchecked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame<'a> {
    pub header: FrameHeader,
    pub bytes: &'a [u8],
}

impl<'a> Frame<'a> {
    /// Split the first frame from a stream that starts at a syncword.
    ///
    /// # Errors
    /// Returns a header error or the number of bytes needed for the frame.
    pub fn parse(input: &'a [u8]) -> Result<(Self, &'a [u8]), Error> {
        let header = FrameHeader::parse(input)?;
        if input.len() < header.frame_len {
            return Err(Error::Truncated {
                required: header.frame_len,
                actual: input.len(),
            });
        }
        let (bytes, rest) = input.split_at(header.frame_len);
        Ok((Self { header, bytes }, rest))
    }
}
