#![no_std]
#![forbid(unsafe_code)]

//! Bounded DTS Coherent Acoustics Core parsing and scalar synthesis.
//! See `docs/AUDIO_FORMATS.md` for the source and supported syntax.

mod dvd;
pub use dvd::{DvdFrameAssembler, PacketError};
mod bits;
mod coding;
pub use coding::{ChannelHeader, CoreHeader, HeaderError, MAX_PRIMARY_CHANNELS};
mod cosine_tables;
mod filter_tables;
#[cfg(feature = "f32-synthesis")]
mod filter_tables_f32 {
    pub(crate) use crate::filter_tables::{
        LFE_64_F32 as LFE_64, LFE_128_F32 as LFE_128, NONPERFECT_QMF_F32 as NONPERFECT_QMF,
        PERFECT_QMF_F32 as PERFECT_QMF,
    };
}
mod huffman_tables;
mod quant_tables;
mod scale_codes;
mod side;
mod vq_tables;
pub use side::{SideError, SubframeSideInfo};
mod sample;
pub use sample::{SampleError, read_sample_indices};
mod subframe;
pub use subframe::{CodedSubframe, PredictionState, QuantError, SubframeError};
mod synthesis;
pub use synthesis::{Synthesis, SynthesisError};

/// Scalar sample type used by Core reconstruction and synthesis.
#[cfg(feature = "f32-synthesis")]
pub type Sample = f32;
/// Double-precision reference sample type.
#[cfg(not(feature = "f32-synthesis"))]
pub type Sample = f64;

#[cfg(feature = "f32-synthesis")]
#[allow(clippy::cast_possible_truncation)] // The P4 deliberately narrows reference coefficients.
pub(crate) const fn narrow<const N: usize>(source: &[f64; N]) -> [f32; N] {
    let mut result = [0.0; N];
    let mut index = 0;
    while index < N {
        result[index] = source[index] as f32;
        index += 1;
    }
    result
}

/// Bytes needed for sync, frame length, channel arrangement, rate, and bitrate.
pub const HEADER_LEN: usize = 10;
/// Largest core frame size given by the 14-bit FSIZE field.
pub const MAX_FRAME_LEN: usize = 16_384;
/// Largest Core frame output from the seven-bit NBLKS field.
pub const MAX_SAMPLES_PER_FRAME: usize = 4_096;

/// Core frame fields needed to find the next frame and size its PCM output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    pub frame_len: usize,
    /// Valid PCM samples per channel. A termination frame omits its deficit.
    pub samples_per_channel: usize,
    /// Coded sample window before termination-frame padding is removed.
    pub coded_samples_per_channel: usize,
    /// Deficit samples in a termination frame, or zero in a normal frame.
    pub termination_deficit: u8,
    pub sample_rate_hz: u32,
    pub target_bit_rate_bps: Option<u32>,
    pub channel_arrangement: u8,
    pub has_header_crc: bool,
}

/// A malformed or unsupported core frame prefix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Truncated { required: usize, actual: usize },
    InvalidSyncword,
    UnsupportedFrameType,
    InvalidBlockCount,
    InvalidFrameLength,
    UnsupportedChannelArrangement,
    ReservedSampleRate,
    ReservedBitRate,
}

/// Read at most 32 bits from the first ten bytes, MSB first.
fn field(bytes: &[u8; HEADER_LEN], offset: usize, width: usize) -> u32 {
    let mut value = 0_u32;
    for bit in offset..offset + width {
        value = (value << 1) | u32::from((bytes[bit / 8] >> (7 - bit % 8)) & 1);
    }
    value
}

impl FrameHeader {
    /// Parse a 16-bit big-endian DTS Core frame prefix.
    ///
    /// This validates the frame boundary and basic format only. It does not
    /// validate the rest of the header, CRC, or coded audio.
    ///
    /// # Errors
    /// Returns an error for a short prefix, unsupported packing or frame type,
    /// or a reserved field value.
    #[allow(clippy::cast_possible_truncation)] // All extracted fields fit in six bits.
    pub fn parse(input: &[u8]) -> Result<Self, Error> {
        let prefix: &[u8; HEADER_LEN] = input
            .get(..HEADER_LEN)
            .ok_or(Error::Truncated {
                required: HEADER_LEN,
                actual: input.len(),
            })?
            .try_into()
            .map_err(|_| Error::Truncated {
                required: HEADER_LEN,
                actual: input.len(),
            })?;
        if prefix[..4] != [0x7f, 0xfe, 0x80, 0x01] {
            return Err(Error::InvalidSyncword);
        }
        // ETSI TS 102 114 V1.4.1 (2012-09), 5.3.1, Table 5-1.
        // FTYPE=0 permits a shortened final frame. ETSI 5.3.1, Tables 5-2–5-3.
        let termination_deficit = match (field(prefix, 32, 1), field(prefix, 33, 5)) {
            (1, 31) => 0,
            (0, short @ 0..=30) => short as u8 + 1,
            _ => return Err(Error::UnsupportedFrameType),
        };
        let blocks = field(prefix, 39, 7) as usize + 1;
        if (termination_deficit == 0 && !matches!(blocks, 8 | 16 | 32 | 64 | 128))
            || (termination_deficit != 0 && !(6..=128).contains(&blocks))
        {
            return Err(Error::InvalidBlockCount);
        }
        let frame_len = field(prefix, 46, 14) as usize + 1;
        if frame_len < 96 {
            return Err(Error::InvalidFrameLength);
        }
        let channel_arrangement = field(prefix, 60, 6) as u8;
        if channel_arrangement > 15 {
            return Err(Error::UnsupportedChannelArrangement);
        }
        let sample_rate_hz = match field(prefix, 66, 4) {
            1 => 8_000,
            2 => 16_000,
            3 => 32_000,
            6 => 11_025,
            7 => 22_050,
            8 => 44_100,
            11 => 12_000,
            12 => 24_000,
            13 => 48_000,
            _ => return Err(Error::ReservedSampleRate),
        };
        // ETSI Table 5-7 gives nominal target rates. Open rate has no target.
        let target_bit_rate_bps = match field(prefix, 70, 5) {
            0 => Some(32_000),
            1 => Some(56_000),
            2 => Some(64_000),
            3 => Some(96_000),
            4 => Some(112_000),
            5 => Some(128_000),
            6 => Some(192_000),
            7 => Some(224_000),
            8 => Some(256_000),
            9 => Some(320_000),
            10 => Some(384_000),
            11 => Some(448_000),
            12 => Some(512_000),
            13 => Some(576_000),
            14 => Some(640_000),
            15 => Some(768_000),
            16 => Some(960_000),
            17 => Some(1_024_000),
            18 => Some(1_152_000),
            19 => Some(1_280_000),
            20 => Some(1_344_000),
            21 => Some(1_408_000),
            22 => Some(1_411_200),
            23 => Some(1_472_000),
            24 => Some(1_536_000),
            29 => None,
            _ => return Err(Error::ReservedBitRate),
        };
        Ok(Self {
            frame_len,
            samples_per_channel: blocks * 32 - usize::from(termination_deficit),
            coded_samples_per_channel: blocks * 32,
            termination_deficit,
            sample_rate_hz,
            target_bit_rate_bps,
            channel_arrangement,
            has_header_crc: field(prefix, 38, 1) != 0,
        })
    }
}

/// DVD `private_stream_1` header before DTS Core data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DvdPacketHeader {
    pub stream_number: u8,
    pub frame_starts: u8,
    /// Payload offset of the first frame start. `None` means no frame starts.
    pub first_frame_offset: Option<usize>,
}

/// Failure to interpret the DVD DTS packet header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DvdPacketError {
    Truncated { actual: usize },
    InvalidSubstream { actual: u8 },
    InvalidPointer,
}

impl DvdPacketHeader {
    /// Parse the four-byte DVD DTS header in one complete PES payload.
    ///
    /// # Errors
    /// Rejects a short payload, a non-DTS substream, or a pointer that does not
    /// identify a frame start or the end of a continuation-only payload.
    pub fn parse(payload: &[u8]) -> Result<Self, DvdPacketError> {
        let header = payload.get(..4).ok_or(DvdPacketError::Truncated {
            actual: payload.len(),
        })?;
        let id = header[0];
        if !(0x88..=0x8f).contains(&id) {
            return Err(DvdPacketError::InvalidSubstream { actual: id });
        }
        let count = header[1];
        let pointer = usize::from(u16::from_be_bytes([header[2], header[3]]));
        // The pointer counts from the last byte of the three-byte audio frame
        // information area: EP 1 278 195 A2, Table 21 and Note 3. The first
        // DTS byte in an uncontinued packet is at payload offset four.
        let first_frame_offset = if count == 0 {
            if pointer != 0 && 3 + pointer != payload.len() {
                return Err(DvdPacketError::InvalidPointer);
            }
            None
        } else {
            let offset = 3 + pointer;
            if pointer == 0 || offset >= payload.len() {
                return Err(DvdPacketError::InvalidPointer);
            }
            Some(offset)
        };
        Ok(Self {
            stream_number: id - 0x88,
            frame_starts: count,
            first_frame_offset,
        })
    }
}

/// A complete borrowed DTS Core frame. Coded audio is not yet validated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame<'a> {
    pub header: FrameHeader,
    pub bytes: &'a [u8],
}

impl<'a> Frame<'a> {
    /// Borrow one complete frame from a stream that starts at a syncword.
    ///
    /// # Errors
    /// Returns a prefix error or the number of bytes needed for a complete frame.
    pub fn parse(input: &'a [u8]) -> Result<Self, Error> {
        let header = FrameHeader::parse(input)?;
        let bytes = input.get(..header.frame_len).ok_or(Error::Truncated {
            required: header.frame_len,
            actual: input.len(),
        })?;
        Ok(Self { header, bytes })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CoreHeader, DvdPacketError, DvdPacketHeader, Error, Frame, FrameHeader, SubframeSideInfo,
    };

    #[test]
    fn parses_project_generated_stereo_prefix() {
        // Reproduce with tools/dts/generate-fixtures.sh. Header fields are
        // independently described by ETSI TS 102 114 V1.4.1, 5.3.1.
        let prefix = [0x7f, 0xfe, 0x80, 0x01, 0xfc, 0x3c, 0x3f, 0xf0, 0xb5, 0xe0];
        let header = FrameHeader::parse(&prefix).unwrap();
        assert_eq!(header.frame_len, 1024);
        assert_eq!(header.samples_per_channel, 512);
        assert_eq!(header.sample_rate_hz, 48_000);
        assert_eq!(header.channel_arrangement, 2);
        assert_eq!(header.target_bit_rate_bps, Some(768_000));
        assert!(!header.has_header_crc);
        assert_eq!(
            Frame::parse(&prefix),
            Err(Error::Truncated {
                required: 1024,
                actual: 10
            })
        );
    }

    #[test]
    fn rejects_short_and_corrupt_prefixes() {
        let original = [0x7f, 0xfe, 0x80, 0x01, 0xfc, 0x3c, 0x3f, 0xf0, 0xb5, 0xe0];
        for len in 0..10 {
            assert_eq!(
                FrameHeader::parse(&original[..len]),
                Err(Error::Truncated {
                    required: 10,
                    actual: len
                })
            );
        }
        let mut changed = original;
        changed[0] = 0;
        assert_eq!(FrameHeader::parse(&changed), Err(Error::InvalidSyncword));
        changed = original;
        changed[4] &= 0x7f;
        assert_eq!(
            FrameHeader::parse(&changed),
            Err(Error::UnsupportedFrameType)
        );
        // FTYPE=0, SHORT=4: 512 coded samples and a five-sample deficit.
        changed[4] = 0x10;
        let termination = FrameHeader::parse(&changed).unwrap();
        assert_eq!(termination.coded_samples_per_channel, 512);
        assert_eq!(termination.samples_per_channel, 507);
        assert_eq!(termination.termination_deficit, 5);
    }

    #[test]
    fn walks_project_generated_core_frames() {
        for (bytes, arrangement, frame_len) in [
            (
                &include_bytes!("../../../testdata/dts/stereo48.dts")[..],
                2,
                1024,
            ),
            (
                &include_bytes!("../../../testdata/dts/surround51.dts")[..],
                9,
                2048,
            ),
        ] {
            let mut offset = 0;
            let mut frames = 0;
            while offset < bytes.len() {
                let frame = Frame::parse(&bytes[offset..]).unwrap();
                assert_eq!(frame.header.sample_rate_hz, 48_000);
                assert_eq!(frame.header.channel_arrangement, arrangement);
                assert_eq!(frame.bytes.len(), frame_len);
                offset += frame.bytes.len();
                frames += 1;
            }
            assert_eq!(frames, 24);
        }
    }

    #[test]
    fn parses_generated_core_coding_headers() {
        for (bytes, channels, lfe) in [
            (
                &include_bytes!("../../../testdata/dts/stereo48.dts")[..],
                2,
                0,
            ),
            (
                &include_bytes!("../../../testdata/dts/surround51.dts")[..],
                5,
                2,
            ),
        ] {
            let mut offset = 0;
            while offset < bytes.len() {
                let frame = Frame::parse(&bytes[offset..]).unwrap();
                let coding = CoreHeader::parse(frame.bytes).unwrap();
                assert_eq!(coding.primary_channels, channels);
                assert_eq!(coding.lfe_interpolation, lfe);
                assert!(coding.subframe_bit_offset < frame.bytes.len() * 8);
                assert!(coding.subframes > 0);
                for channel in &coding.channels[..usize::from(channels)] {
                    assert!((2..=32).contains(&channel.active_subbands));
                }
                let side = SubframeSideInfo::parse_first(frame.bytes, &coding).unwrap();
                assert!(side.audio_bit_offset < frame.bytes.len() * 8);
                assert_eq!(side.subsubframes, 2);
                offset += frame.bytes.len();
            }
        }
    }

    #[test]
    fn parses_generated_mux_dts_packet_headers() {
        // Observed from the generated VOB. Reproduce with the fixture command
        // in testdata/dts/manifest.json. No muxer implementation was read.
        let first = DvdPacketHeader::parse(&[0x88, 2, 0, 1, 0x7f]).unwrap();
        assert_eq!(first.stream_number, 0);
        assert_eq!(first.frame_starts, 2);
        assert_eq!(first.first_frame_offset, Some(4));
        let mut continued = [0_u8; 50];
        continued[..4].copy_from_slice(&[0x88, 2, 0, 37]);
        assert_eq!(
            DvdPacketHeader::parse(&continued)
                .unwrap()
                .first_frame_offset,
            Some(40)
        );
        let mut continuation_only = [0_u8; 403];
        continuation_only[..4].copy_from_slice(&[0x88, 0, 1, 0x90]);
        assert_eq!(
            DvdPacketHeader::parse(&continuation_only)
                .unwrap()
                .first_frame_offset,
            None
        );
        assert_eq!(
            DvdPacketHeader::parse(&[0x80, 1, 0, 1, 0x7f]),
            Err(DvdPacketError::InvalidSubstream { actual: 0x80 })
        );
    }
}
