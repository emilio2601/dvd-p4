#![no_std]
#![forbid(unsafe_code)]

//! Allocation-free AC-3 frame parsing and scalar PCM decoding.
//!
//! Input starts at a syncword in a byte-aligned elementary stream. DVD PES
//! headers must be removed by the caller. The decoder validates CRCs and emits
//! native-channel PCM. Playback gain and downmix belong to the caller.
//! See `docs/AC3.md` for the specification and supported subset.

mod allocation;
mod bits;
mod decoder;
mod mantissa;
mod synthesis;
#[cfg(feature = "f32-synthesis")]
pub(crate) type Coefficient = f32;
#[cfg(not(feature = "f32-synthesis"))]
pub(crate) type Coefficient = f64;
// Generated trigonometric samples retain the generator's numeric precision.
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
pub use decoder::{
    AudioFormat, DecodeError, DecodedFrame, Decoder, MAX_CHANNELS, MixMetadata, SAMPLES_PER_FRAME,
    Workspace,
};

/// Bytes needed for syncinfo and the first byte of bit stream information.
pub const HEADER_LEN: usize = 6;

/// Validated frame boundary metadata, not a complete bit stream header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    /// First CRC word as transmitted. Its value has not been checked.
    pub crc1: u16,
    /// Samples per second for each channel.
    pub sample_rate_hz: u32,
    /// Nominal encoded bit rate in bits per second.
    pub bit_rate_bps: u32,
    /// Complete frame length, including syncword and CRC words.
    pub frame_len: usize,
    /// Supported bit stream identification (`0..=8`).
    pub bsid: u8,
    /// Raw bit stream service mode. Interpretation also needs `acmod`.
    pub bsmod: u8,
}

/// Frame parsing failures. No input or output state is changed on error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// More input is needed. Lengths are measured from the syncword.
    Truncated { required: usize, actual: usize },
    /// The input does not start with the AC-3 syncword.
    InvalidSyncword { actual: u16 },
    /// The sample rate code is reserved.
    ReservedSampleRate,
    /// The frame size code is outside `0..=37`.
    InvalidFrameSizeCode { code: u8 },
    /// The bit stream version is outside this parser's subset.
    UnsupportedBitstreamId { bsid: u8 },
}

impl FrameHeader {
    /// Parse the six-byte prefix of a normal byte-order AC-3 frame.
    ///
    /// Extra input is ignored. The frame body need not be present. Versions
    /// above 8, including Enhanced AC-3, are not supported.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] for a short prefix, bad syncword, unsupported version,
    /// reserved sample rate, or invalid frame size code, in that order.
    pub fn parse(input: &[u8]) -> Result<Self, Error> {
        let prefix = input.get(..HEADER_LEN).ok_or(Error::Truncated {
            required: HEADER_LEN,
            actual: input.len(),
        })?;
        let syncword = u16::from_be_bytes([prefix[0], prefix[1]]);
        if syncword != 0x0b77 {
            return Err(Error::InvalidSyncword { actual: syncword });
        }
        // Check bsid before interpreting fields that differ in Enhanced AC-3.
        let bsid = prefix[5] >> 3;
        if bsid > 8 {
            return Err(Error::UnsupportedBitstreamId { bsid });
        }
        let sample_rate_hz = match prefix[4] >> 6 {
            0 => 48_000,
            1 => 44_100,
            2 => 32_000,
            _ => return Err(Error::ReservedSampleRate),
        };
        let code = prefix[4] & 0x3f;
        if code > 37 {
            return Err(Error::InvalidFrameSizeCode { code });
        }
        // ETSI TS 102 366 V1.3.1, 4.4.1.4 and Table 4.13.
        // Rate groups grow by powers of two through 512 kbit/s; the last
        // two groups are 576 and 640 kbit/s. Derive lengths in 16-bit words.
        let group = u16::from(code / 2);
        let rate_kbps = if group < 16 {
            (32 + 8 * (group % 4)) << (group / 4)
        } else {
            512 + 64 * (group - 16)
        };
        let words = usize::from(rate_kbps) * 96_000
            / match sample_rate_hz {
                48_000 => 48_000,
                44_100 => 44_100,
                _ => 32_000,
            }
            + if sample_rate_hz == 44_100 {
                usize::from(code & 1)
            } else {
                0
            };
        let frame_len = words * 2;
        Ok(Self {
            crc1: u16::from_be_bytes([prefix[2], prefix[3]]),
            sample_rate_hz,
            bit_rate_bps: u32::from(rate_kbps) * 1000,
            frame_len,
            bsid,
            bsmod: prefix[5] & 7,
        })
    }
}

/// One complete borrowed frame with unchecked CRCs and audio syntax.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame<'a> {
    /// Boundary metadata from this frame's prefix.
    pub header: FrameHeader,
    /// Encoded bytes, including syncword and CRC words.
    pub bytes: &'a [u8],
}

impl<'a> Frame<'a> {
    /// Split the first complete frame from input and return the remaining bytes.
    ///
    /// This function does not search for syncwords or validate the frame body.
    /// The caller retains partial input and supplies it again with more bytes.
    ///
    /// # Errors
    ///
    /// Returns a header error or [`Error::Truncated`] with the frame length.
    pub fn parse(input: &'a [u8]) -> Result<(Self, &'a [u8]), Error> {
        let header = FrameHeader::parse(input)?;
        if input.len() < header.frame_len {
            return Err(Error::Truncated {
                required: header.frame_len,
                actual: input.len(),
            });
        }
        let (bytes, remaining) = input.split_at(header.frame_len);
        Ok((Self { header, bytes }, remaining))
    }
}
