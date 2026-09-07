#![no_std]
#![forbid(unsafe_code)]

//! Strict, allocation-free DVD-Video LPCM packet parsing and unpacking.
//!
//! The decoder accepts the complete payload of an MPEG-2 `private_stream_1`
//! PES packet. It supports only 48 kHz, 16-bit, two-channel LPCM and emits
//! canonical signed 16-bit little-endian, left/right-interleaved samples.
//!
//! Format fields are validated strictly. After the first packet establishes
//! synchronization, audio-frame boundaries and timestamps are derived from the
//! running byte count and the first PTS; a substream header that disagrees with
//! that derivation is reported, not rejected, because common authoring tools
//! emit static or incorrect pointer and count fields.

#[cfg(test)]
extern crate std;

/// Size of the DVD LPCM substream header before audio bytes.
pub const HEADER_LEN: usize = 7;
/// Number of PCM sample frames in a 48 kHz DVD LPCM audio frame.
pub const SAMPLES_PER_ACCESS_UNIT: u64 = 80;
/// Number of input bytes in a supported stereo sample frame.
pub const BYTES_PER_SAMPLE_FRAME: usize = 4;
/// Number of input bytes in a supported DVD LPCM audio frame.
pub const BYTES_PER_ACCESS_UNIT: u64 = 320;
/// DVD/MPEG presentation timestamp modulus.
pub const PTS_MODULUS: u64 = 1_u64 << 33;
const PTS_HALF_RANGE: u64 = PTS_MODULUS / 2;
const EXACT_TICKS_PER_PTS_TICK: u64 = 8;
const EXACT_TICKS_PER_SAMPLE: u64 = 15;
const _: () =
    assert!(SAMPLES_PER_ACCESS_UNIT * BYTES_PER_SAMPLE_FRAME as u64 == BYTES_PER_ACCESS_UNIT);

/// The only PCM format accepted by this crate's MVP decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Format {
    /// Samples per second, per channel.
    pub sample_rate_hz: u32,
    /// Bits in each channel sample.
    pub bits_per_sample: u8,
    /// Interleaved channel count.
    pub channels: u8,
}

impl Format {
    /// DVD-P4 companion PCM format.
    pub const MVP: Self = Self {
        sample_rate_hz: 48_000,
        bits_per_sample: 16,
        channels: 2,
    };
}

/// Parsed fields from the fixed seven-byte DVD LPCM substream header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PacketHeader {
    /// Complete substream identifier (`0xa0..=0xa7`).
    pub substream_id: u8,
    /// Number of audio-frame starts in this PES payload.
    pub access_unit_count: u8,
    /// One-based pointer measured from the pointer field's last byte.
    pub first_access_unit_pointer: u16,
    /// Audio-frame number carried in the low five header bits.
    pub audio_frame_number: u8,
    /// Whether emphasis is signaled.
    pub emphasis: bool,
    /// Whether mute is signaled.
    pub mute: bool,
    /// Dynamic-range-control byte.
    pub dynamic_range_control: u8,
    /// Decoded audio format.
    pub format: Format,
}

impl PacketHeader {
    /// Parse and validate a DVD LPCM substream header.
    ///
    /// # Errors
    ///
    /// Returns a typed error for truncation, a non-LPCM identifier, reserved
    /// bits, or a format outside the supported MVP subset.
    pub fn parse(payload: &[u8]) -> Result<Self, Error> {
        let header = payload.get(..HEADER_LEN).ok_or(Error::TruncatedHeader {
            actual: payload.len(),
        })?;

        let substream_id = header[0];
        if !(0xa0..=0xa7).contains(&substream_id) {
            return Err(Error::NotLpcmSubstream { substream_id });
        }
        if header[4] & 0x20 != 0 || header[5] & 0x08 != 0 {
            return Err(Error::ReservedHeaderBits);
        }

        let quantization_code = header[5] >> 6;
        let sample_rate_code = (header[5] >> 4) & 0x03;
        let channels = (header[5] & 0x07) + 1;
        let format = match (quantization_code, sample_rate_code, channels) {
            (0, 0, 2) => Format::MVP,
            _ => {
                return Err(Error::UnsupportedFormat {
                    quantization_code,
                    sample_rate_code,
                    channels,
                });
            }
        };

        Ok(Self {
            substream_id,
            access_unit_count: header[1],
            first_access_unit_pointer: u16::from_be_bytes([header[2], header[3]]),
            audio_frame_number: header[4] & 0x1f,
            emphasis: header[4] & 0x80 != 0,
            mute: header[4] & 0x40 != 0,
            dynamic_range_control: header[6],
            format,
        })
    }
}

/// An unwrapped PTS association with a global decoded sample position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PtsAnchor {
    /// Zero-based stereo sample-frame position in decoder output.
    pub sample: u64,
    /// PTS extended beyond the 33-bit MPEG wrap.
    pub extended_pts_90khz: u64,
}

/// Exact presentation time in units of 1/720,000 second.
///
/// This scale represents both 90 kHz PTS ticks and individual 48 kHz sample
/// positions without rounding.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct ExactTimestamp {
    ticks_720khz: u64,
}

impl ExactTimestamp {
    /// Exact timestamp numerator with an implicit 720,000 denominator.
    #[must_use]
    pub const fn ticks_720khz(self) -> u64 {
        self.ticks_720khz
    }

    /// Whole 90 kHz ticks in the timestamp.
    #[must_use]
    pub const fn whole_90khz(self) -> u64 {
        self.ticks_720khz / EXACT_TICKS_PER_PTS_TICK
    }

    /// Remaining eighths of a 90 kHz tick.
    #[must_use]
    pub const fn eighths(self) -> u8 {
        (self.ticks_720khz % EXACT_TICKS_PER_PTS_TICK) as u8
    }
}

/// Boundary fields the substream header should have carried, recorded when the
/// header disagrees with the byte-phase-derived audio-frame boundaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeaderDisagreement {
    /// Pointer implied by the running 320-byte phase; zero when no audio frame
    /// starts in the packet.
    pub expected_first_access_unit_pointer: u16,
    /// Number of audio-frame starts implied by the running 320-byte phase.
    pub expected_access_unit_count: u8,
}

/// Metadata for samples produced by one successful packet call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PacketOutput {
    /// Bytes initialized in the caller's output buffer.
    pub bytes_written: usize,
    /// Complete stereo sample frames produced.
    pub sample_frames: usize,
    /// Global sample position of the first produced frame.
    pub first_sample: u64,
    /// Exact time of `first_sample`, when a PTS anchor is available.
    pub first_timestamp: Option<ExactTimestamp>,
    /// The PTS carried by this PES and the sample it resolves to.
    pub pts_anchor: Option<PtsAnchor>,
    /// PTS minus the sample-derived time of `pts_anchor`'s sample, in
    /// 1/720,000-second units. Zero for an exact PTS or the first anchor.
    pub pts_deviation_720khz: i8,
    /// Set when the header's pointer or count disagrees with the byte phase.
    pub header_disagreement: Option<HeaderDisagreement>,
}

/// Deterministic decoder failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The selected DVD LPCM stream number is outside `0..=7`.
    InvalidStreamNumber { stream_number: u8 },
    /// Fewer than seven private-stream payload bytes were provided.
    TruncatedHeader { actual: usize },
    /// The payload does not identify a DVD LPCM substream.
    NotLpcmSubstream { substream_id: u8 },
    /// A packet belongs to another DVD LPCM substream.
    UnexpectedSubstream { expected: u8, actual: u8 },
    /// A reserved header bit was nonzero.
    ReservedHeaderBits,
    /// The signaled format is outside the MVP subset.
    UnsupportedFormat {
        quantization_code: u8,
        sample_rate_code: u8,
        channels: u8,
    },
    /// A later packet changed the stream's format descriptor.
    FormatChanged {
        quantization_code: u8,
        sample_rate_code: u8,
        channels: u8,
    },
    /// The synchronizing packet's pointer does not identify a payload byte.
    InvalidFirstAccessUnitPointer { pointer: u16 },
    /// The first packet did not declare an access-unit boundary for sync.
    NoInitialAccessUnit,
    /// A PES PTS was present but the packet retained no audio bytes.
    PtsWithoutSamples,
    /// A supplied MPEG PTS was not a 33-bit value.
    PtsOutOfRange { pts_90khz: u64 },
    /// A PTS moved backward or jumped by at least half the wrap range.
    PtsMovedBackward { previous_raw: u64, current_raw: u64 },
    /// A PTS resolved to a sample outside the packet that carried it.
    TimestampDiscontinuity {
        extended_pts_90khz: u64,
        sample: u64,
        first_sample: u64,
        last_sample: u64,
    },
    /// The output slice cannot hold all complete samples in the packet.
    OutputTooSmall { required: usize, available: usize },
    /// Stream finalization found part of a stereo sample frame.
    IncompleteSampleGroup { bytes: u8 },
    /// Checked integer arithmetic could not represent a result.
    ArithmeticOverflow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FormatCode {
    quantization: u8,
    sample_rate: u8,
    channels: u8,
}

impl FormatCode {
    fn from_payload(payload: &[u8]) -> Self {
        Self {
            quantization: payload[5] >> 6,
            sample_rate: (payload[5] >> 4) & 0x03,
            channels: (payload[5] & 0x07) + 1,
        }
    }
}

/// Stateful, allocation-free decoder for one selected DVD LPCM substream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Decoder {
    substream_id: u8,
    initialized: bool,
    format_code: Option<FormatCode>,
    stream_bytes: u64,
    carry: [u8; BYTES_PER_SAMPLE_FRAME - 1],
    carry_len: u8,
    timeline_anchor: Option<PtsAnchor>,
    last_pts_raw: Option<u64>,
    last_pts_extended: Option<u64>,
}

impl Decoder {
    /// Construct a decoder for DVD LPCM stream number `0..=7`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidStreamNumber`] for a number above seven.
    pub const fn new(stream_number: u8) -> Result<Self, Error> {
        if stream_number > 7 {
            return Err(Error::InvalidStreamNumber { stream_number });
        }
        Ok(Self {
            substream_id: 0xa0 | stream_number,
            initialized: false,
            format_code: None,
            stream_bytes: 0,
            carry: [0; BYTES_PER_SAMPLE_FRAME - 1],
            carry_len: 0,
            timeline_anchor: None,
            last_pts_raw: None,
            last_pts_extended: None,
        })
    }

    /// Return the selected complete DVD LPCM substream identifier.
    #[must_use]
    pub const fn substream_id(&self) -> u8 {
        self.substream_id
    }

    /// Decode one complete `private_stream_1` PES payload transactionally.
    ///
    /// On error, neither decoder state nor the output slice is modified.
    ///
    /// # Errors
    ///
    /// Returns a typed [`Error`] for any unsupported or malformed header, a
    /// synchronizing packet without a usable boundary, a timestamp that does
    /// not belong to the packet, insufficient output capacity, or
    /// checked-arithmetic failure.
    pub fn push_packet(
        &mut self,
        payload: &[u8],
        pts_90khz: Option<u64>,
        output: &mut [u8],
    ) -> Result<PacketOutput, Error> {
        let mut next = *self;
        let plan = next.plan_packet(payload, pts_90khz, output.len())?;
        write_samples(
            &self.carry[..usize::from(self.carry_len)],
            &payload[plan.audio_start..],
            &mut output[..plan.bytes_written],
        );
        *self = next;
        Ok(plan.output)
    }

    /// Verify that the byte stream ends on a complete stereo sample frame.
    ///
    /// # Errors
    ///
    /// Returns [`Error::IncompleteSampleGroup`] when one to three input bytes
    /// remain buffered.
    pub fn finish(&self) -> Result<(), Error> {
        if self.carry_len == 0 {
            Ok(())
        } else {
            Err(Error::IncompleteSampleGroup {
                bytes: self.carry_len,
            })
        }
    }

    fn plan_packet(
        &mut self,
        payload: &[u8],
        pts_90khz: Option<u64>,
        output_len: usize,
    ) -> Result<PacketPlan, Error> {
        let (header, format_code) = self.parse_packet_header(payload)?;
        self.format_code = Some(format_code);

        if let Some(pts) = pts_90khz
            && pts >= PTS_MODULUS
        {
            return Err(Error::PtsOutOfRange { pts_90khz: pts });
        }

        let audio = &payload[HEADER_LEN..];
        let boundaries = if self.initialized {
            self.continuation_boundaries(header, audio)?
        } else {
            Self::synchronizing_boundaries(header, audio)?
        };
        let audio_start = HEADER_LEN
            .checked_add(boundaries.discarded)
            .ok_or(Error::ArithmeticOverflow)?;
        let kept_audio_len = payload.len() - audio_start;
        let kept_audio_u64 =
            u64::try_from(kept_audio_len).map_err(|_| Error::ArithmeticOverflow)?;

        let first_sample = self.stream_bytes / BYTES_PER_SAMPLE_FRAME as u64;
        let end_bytes = self
            .stream_bytes
            .checked_add(kept_audio_u64)
            .ok_or(Error::ArithmeticOverflow)?;

        let (pts_anchor, pts_deviation_720khz) = match pts_90khz {
            None => (None, 0),
            Some(_) if kept_audio_len == 0 => return Err(Error::PtsWithoutSamples),
            Some(raw) => {
                let last_sample = (end_bytes - 1) / BYTES_PER_SAMPLE_FRAME as u64;
                let (anchor, deviation) =
                    self.attach_pts(raw, boundaries.pointed_sample, first_sample, last_sample)?;
                (Some(anchor), deviation)
            }
        };

        let carry_len = usize::from(self.carry_len);
        let combined_len = carry_len
            .checked_add(kept_audio_len)
            .ok_or(Error::ArithmeticOverflow)?;
        let sample_frames = combined_len / BYTES_PER_SAMPLE_FRAME;
        let bytes_written = sample_frames
            .checked_mul(BYTES_PER_SAMPLE_FRAME)
            .ok_or(Error::ArithmeticOverflow)?;
        if output_len < bytes_written {
            return Err(Error::OutputTooSmall {
                required: bytes_written,
                available: output_len,
            });
        }

        let first_timestamp = if sample_frames == 0 {
            None
        } else {
            self.timestamp_for(first_sample)?
        };

        let remainder = combined_len % BYTES_PER_SAMPLE_FRAME;
        for index in 0..remainder {
            self.carry[index] = concatenated_byte(
                &self.carry[..carry_len],
                &payload[audio_start..],
                bytes_written + index,
            );
        }
        self.carry_len = u8::try_from(remainder).map_err(|_| Error::ArithmeticOverflow)?;
        self.stream_bytes = end_bytes;
        self.initialized = true;

        Ok(PacketPlan {
            audio_start,
            bytes_written,
            output: PacketOutput {
                bytes_written,
                sample_frames,
                first_sample,
                first_timestamp,
                pts_anchor,
                pts_deviation_720khz,
                header_disagreement: boundaries.disagreement,
            },
        })
    }

    fn parse_packet_header(&self, payload: &[u8]) -> Result<(PacketHeader, FormatCode), Error> {
        if payload.len() < HEADER_LEN {
            return Err(Error::TruncatedHeader {
                actual: payload.len(),
            });
        }
        if !(0xa0..=0xa7).contains(&payload[0]) {
            return Err(Error::NotLpcmSubstream {
                substream_id: payload[0],
            });
        }
        if payload[0] != self.substream_id {
            return Err(Error::UnexpectedSubstream {
                expected: self.substream_id,
                actual: payload[0],
            });
        }
        if payload[4] & 0x20 != 0 || payload[5] & 0x08 != 0 {
            return Err(Error::ReservedHeaderBits);
        }

        let current = FormatCode::from_payload(payload);
        if self.format_code.is_some_and(|previous| previous != current) {
            return Err(Error::FormatChanged {
                quantization_code: current.quantization,
                sample_rate_code: current.sample_rate,
                channels: current.channels,
            });
        }
        Ok((PacketHeader::parse(payload)?, current))
    }

    /// The first packet must point inside its payload; that byte becomes global
    /// sample zero and earlier bytes are discarded as history-less continuation.
    fn synchronizing_boundaries(header: PacketHeader, audio: &[u8]) -> Result<Boundaries, Error> {
        if header.access_unit_count == 0 {
            return Err(Error::NoInitialAccessUnit);
        }
        let invalid = Error::InvalidFirstAccessUnitPointer {
            pointer: header.first_access_unit_pointer,
        };
        let lead = usize::from(header.first_access_unit_pointer)
            .checked_sub(4)
            .ok_or(invalid)?;
        if lead >= audio.len() {
            return Err(invalid);
        }
        let expected_count = count_from_lead(lead, audio.len())?;
        Ok(Boundaries {
            discarded: lead,
            pointed_sample: Some(0),
            disagreement: (header.access_unit_count != expected_count).then_some(
                HeaderDisagreement {
                    expected_first_access_unit_pointer: header.first_access_unit_pointer,
                    expected_access_unit_count: expected_count,
                },
            ),
        })
    }

    /// Later packets keep every byte. The header is compared with the running
    /// phase and reported; it never moves a boundary.
    fn continuation_boundaries(
        &self,
        header: PacketHeader,
        audio: &[u8],
    ) -> Result<Boundaries, Error> {
        let phase = self.stream_bytes % BYTES_PER_ACCESS_UNIT;
        let expected_lead = if phase == 0 {
            0
        } else {
            BYTES_PER_ACCESS_UNIT - phase
        };
        let expected_lead =
            usize::try_from(expected_lead).map_err(|_| Error::ArithmeticOverflow)?;
        let (expected_pointer, expected_count) = if expected_lead >= audio.len() {
            (0, 0)
        } else {
            let pointer =
                u16::try_from(expected_lead + 4).map_err(|_| Error::ArithmeticOverflow)?;
            (pointer, count_from_lead(expected_lead, audio.len())?)
        };
        let disagreement = (header.first_access_unit_pointer != expected_pointer
            || header.access_unit_count != expected_count)
            .then_some(HeaderDisagreement {
                expected_first_access_unit_pointer: expected_pointer,
                expected_access_unit_count: expected_count,
            });

        let pointed_sample = match usize::from(header.first_access_unit_pointer).checked_sub(4) {
            Some(lead) if header.access_unit_count != 0 && lead < audio.len() => {
                let pointed_byte = self
                    .stream_bytes
                    .checked_add(u64::try_from(lead).map_err(|_| Error::ArithmeticOverflow)?)
                    .ok_or(Error::ArithmeticOverflow)?;
                Some(pointed_byte / BYTES_PER_SAMPLE_FRAME as u64)
            }
            _ => None,
        };

        Ok(Boundaries {
            discarded: 0,
            pointed_sample,
            disagreement,
        })
    }

    /// Attach a PES PTS to a sample of the current packet.
    ///
    /// The first PTS anchors the timeline at the header's pointed sample. Every
    /// later PTS must resolve, through the anchor, to a sample with at least
    /// one byte in this packet.
    fn attach_pts(
        &mut self,
        raw: u64,
        pointed_sample: Option<u64>,
        first_sample: u64,
        last_sample: u64,
    ) -> Result<(PtsAnchor, i8), Error> {
        let extended = self.unwrap_pts(raw)?;
        let (anchor, deviation) = if let Some(timeline) = self.timeline_anchor {
            let (sample, deviation) = resolve_pts(timeline, extended)?;
            if sample < first_sample || sample > last_sample {
                return Err(Error::TimestampDiscontinuity {
                    extended_pts_90khz: extended,
                    sample,
                    first_sample,
                    last_sample,
                });
            }
            (
                PtsAnchor {
                    sample,
                    extended_pts_90khz: extended,
                },
                deviation,
            )
        } else {
            let anchor = PtsAnchor {
                sample: pointed_sample.unwrap_or(first_sample),
                extended_pts_90khz: extended,
            };
            self.timeline_anchor = Some(anchor);
            (anchor, 0)
        };
        self.last_pts_raw = Some(raw);
        self.last_pts_extended = Some(extended);
        Ok((anchor, deviation))
    }

    fn unwrap_pts(&self, raw: u64) -> Result<u64, Error> {
        match (self.last_pts_raw, self.last_pts_extended) {
            (Some(previous_raw), Some(previous_extended)) => {
                let forward = raw.wrapping_sub(previous_raw) & (PTS_MODULUS - 1);
                if forward >= PTS_HALF_RANGE {
                    return Err(Error::PtsMovedBackward {
                        previous_raw,
                        current_raw: raw,
                    });
                }
                previous_extended
                    .checked_add(forward)
                    .ok_or(Error::ArithmeticOverflow)
            }
            _ => Ok(raw),
        }
    }

    fn timestamp_for(&self, sample: u64) -> Result<Option<ExactTimestamp>, Error> {
        let Some(anchor) = self.timeline_anchor else {
            return Ok(None);
        };
        if sample < anchor.sample {
            return Ok(None);
        }
        let base = anchor
            .extended_pts_90khz
            .checked_mul(EXACT_TICKS_PER_PTS_TICK)
            .ok_or(Error::ArithmeticOverflow)?;
        let delta = sample
            .checked_sub(anchor.sample)
            .ok_or(Error::ArithmeticOverflow)?
            .checked_mul(EXACT_TICKS_PER_SAMPLE)
            .ok_or(Error::ArithmeticOverflow)?;
        Ok(Some(ExactTimestamp {
            ticks_720khz: base.checked_add(delta).ok_or(Error::ArithmeticOverflow)?,
        }))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Boundaries {
    discarded: usize,
    pointed_sample: Option<u64>,
    disagreement: Option<HeaderDisagreement>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PacketPlan {
    audio_start: usize,
    bytes_written: usize,
    output: PacketOutput,
}

/// Number of 320-byte boundaries at `lead`, `lead + 320`, ... below `audio_len`.
fn count_from_lead(lead: usize, audio_len: usize) -> Result<u8, Error> {
    let following = audio_len - lead - 1;
    let count = 1 + following
        / usize::try_from(BYTES_PER_ACCESS_UNIT).map_err(|_| Error::ArithmeticOverflow)?;
    u8::try_from(count).map_err(|_| Error::ArithmeticOverflow)
}

/// Nearest timeline sample for an extended PTS, with the PTS's signed distance
/// from that sample's exact time in 1/720,000-second units.
fn resolve_pts(anchor: PtsAnchor, extended: u64) -> Result<(u64, i8), Error> {
    let elapsed = extended
        .checked_sub(anchor.extended_pts_90khz)
        .ok_or(Error::ArithmeticOverflow)?
        .checked_mul(EXACT_TICKS_PER_PTS_TICK)
        .ok_or(Error::ArithmeticOverflow)?;
    let position = anchor
        .sample
        .checked_mul(EXACT_TICKS_PER_SAMPLE)
        .ok_or(Error::ArithmeticOverflow)?
        .checked_add(elapsed)
        .ok_or(Error::ArithmeticOverflow)?;
    let half = EXACT_TICKS_PER_SAMPLE / 2;
    let sample = position
        .checked_add(half)
        .ok_or(Error::ArithmeticOverflow)?
        / EXACT_TICKS_PER_SAMPLE;
    let nearest = sample
        .checked_mul(EXACT_TICKS_PER_SAMPLE)
        .ok_or(Error::ArithmeticOverflow)?;
    let deviation = if position >= nearest {
        i8::try_from(position - nearest)
    } else {
        i8::try_from(nearest - position).map(|value| -value)
    }
    .map_err(|_| Error::ArithmeticOverflow)?;
    Ok((sample, deviation))
}

fn concatenated_byte(prefix: &[u8], suffix: &[u8], index: usize) -> u8 {
    if index < prefix.len() {
        prefix[index]
    } else {
        suffix[index - prefix.len()]
    }
}

fn write_samples(prefix: &[u8], suffix: &[u8], output: &mut [u8]) {
    let (targets, remainder) = output.as_chunks_mut::<BYTES_PER_SAMPLE_FRAME>();
    debug_assert!(remainder.is_empty());
    for (sample_index, target) in targets.iter_mut().enumerate() {
        let source = sample_index * BYTES_PER_SAMPLE_FRAME;
        target[0] = concatenated_byte(prefix, suffix, source + 1);
        target[1] = concatenated_byte(prefix, suffix, source);
        target[2] = concatenated_byte(prefix, suffix, source + 3);
        target[3] = concatenated_byte(prefix, suffix, source + 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    const FORMAT_48K_16BIT_STEREO: u8 = 0x01;

    fn raw_packet(count: u8, pointer: u16, frame_number: u8, audio: &[u8]) -> Vec<u8> {
        let mut result = vec![0xa0, count];
        result.extend_from_slice(&pointer.to_be_bytes());
        result.extend_from_slice(&[frame_number & 0x1f, FORMAT_48K_16BIT_STEREO, 0x80]);
        result.extend_from_slice(audio);
        result
    }

    /// A packet whose header agrees with the given lead, as a conforming
    /// muxer would write it.
    fn packet(audio: &[u8], lead: usize, frame_number: usize) -> Vec<u8> {
        assert!(lead <= audio.len());
        let count = if lead == audio.len() {
            0
        } else {
            1 + (audio.len() - lead - 1) / 320
        };
        let pointer = if count == 0 { 0 } else { lead + 4 };
        raw_packet(
            u8::try_from(count).unwrap(),
            u16::try_from(pointer).unwrap(),
            u8::try_from(frame_number & 0x1f).unwrap(),
            audio,
        )
    }

    fn patterned_audio(sample_frames: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(sample_frames * 4);
        for index in 0..sample_frames {
            let left = i16::try_from(index % 30_000).unwrap().wrapping_sub(15_000);
            let right = 14_999_i16.wrapping_sub(i16::try_from(index % 30_000).unwrap());
            bytes.extend_from_slice(&left.to_be_bytes());
            bytes.extend_from_slice(&right.to_be_bytes());
        }
        bytes
    }

    fn expected_little_endian(big_endian: &[u8]) -> Vec<u8> {
        let mut expected = Vec::with_capacity(big_endian.len());
        let (samples, remainder) = big_endian.as_chunks::<4>();
        assert!(remainder.is_empty());
        for sample in samples {
            expected.extend_from_slice(&[sample[1], sample[0], sample[3], sample[2]]);
        }
        expected
    }

    #[test]
    fn parses_header_fields() {
        let payload = [0xa7, 2, 0x01, 0x04, 0xdf, 0x01, 0x55];
        assert_eq!(
            PacketHeader::parse(&payload),
            Ok(PacketHeader {
                substream_id: 0xa7,
                access_unit_count: 2,
                first_access_unit_pointer: 260,
                audio_frame_number: 31,
                emphasis: true,
                mute: true,
                dynamic_range_control: 0x55,
                format: Format::MVP,
            })
        );
    }

    #[test]
    fn converts_unmistakable_signed_stereo_samples() {
        let mut audio = vec![0; 320];
        audio[..16].copy_from_slice(&[
            0x12, 0x34, 0xed, 0xcc, 0x80, 0x00, 0x7f, 0xff, 0xff, 0xff, 0x00, 0x01, 0x01, 0x02,
            0xfe, 0xfd,
        ]);
        let payload = packet(&audio, 0, 0);
        let mut output = vec![0xaa; 320];
        let result = Decoder::new(0)
            .unwrap()
            .push_packet(&payload, Some(90_000), &mut output)
            .unwrap();
        assert_eq!(result.bytes_written, 320);
        assert_eq!(result.sample_frames, 80);
        assert_eq!(result.header_disagreement, None);
        assert_eq!(
            &output[..16],
            &[
                0x34, 0x12, 0xcc, 0xed, 0x00, 0x80, 0xff, 0x7f, 0xff, 0xff, 0x01, 0x00, 0x02, 0x01,
                0xfd, 0xfe,
            ]
        );
    }

    #[test]
    fn discards_initial_continuation_and_uses_first_access_unit() {
        let mut audio = vec![0xde, 0xad, 0xbe, 0xef, 0x11, 0x22, 0x33, 0x44];
        audio.extend_from_slice(&patterned_audio(80));
        let payload = packet(&audio, 8, 0);
        let mut output = vec![0; 320];
        let result = Decoder::new(0)
            .unwrap()
            .push_packet(&payload, Some(123), &mut output)
            .unwrap();
        assert_eq!(result.first_sample, 0);
        assert_eq!(result.pts_anchor.unwrap().sample, 0);
        assert_eq!(output, expected_little_endian(&audio[8..]));
    }

    #[test]
    fn preserves_every_byte_partition_across_pes_packets() {
        let audio = patterned_audio(240);
        let expected = expected_little_endian(&audio);
        for split_within_unit in 0..320 {
            let split = 320 + split_within_unit;
            let first = packet(&audio[..split], 0, 0);
            let second_lead = if split_within_unit == 0 {
                0
            } else {
                320 - split_within_unit
            };
            let second = packet(&audio[split..], second_lead, 1);
            let mut decoder = Decoder::new(0).unwrap();
            let mut first_output = vec![0; split + 4];
            let first_result = decoder
                .push_packet(&first, Some(1000), &mut first_output)
                .unwrap();
            let mut second_output = vec![0; audio.len() - split + 4];
            let second_result = decoder
                .push_packet(&second, None, &mut second_output)
                .unwrap();
            assert_eq!(first_result.header_disagreement, None);
            assert_eq!(second_result.header_disagreement, None);
            first_output.truncate(first_result.bytes_written);
            second_output.truncate(second_result.bytes_written);
            first_output.extend_from_slice(&second_output);
            assert_eq!(first_output, expected, "partition {split_within_unit}");
            assert_eq!(decoder.finish(), Ok(()));
        }
    }

    #[test]
    fn pts_propagates_with_exact_fractional_sample_time() {
        let audio = patterned_audio(160);
        let first = packet(&audio[..324], 0, 0);
        let second = packet(&audio[324..], 316, 1);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = vec![0; 400];
        let first_result = decoder.push_packet(&first, Some(900), &mut output).unwrap();
        assert_eq!(first_result.first_timestamp.unwrap().whole_90khz(), 900);
        let second_result = decoder.push_packet(&second, None, &mut output).unwrap();
        assert_eq!(second_result.first_sample, 81);
        let timestamp = second_result.first_timestamp.unwrap();
        assert_eq!(timestamp.whole_90khz(), 1051);
        assert_eq!(timestamp.eighths(), 7);
    }

    #[test]
    fn unwraps_pts_across_33_bit_boundary() {
        let audio = patterned_audio(160);
        let first = packet(&audio[..320], 0, 0);
        let second = packet(&audio[320..], 0, 1);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = vec![0; 320];
        let first_result = decoder
            .push_packet(&first, Some(PTS_MODULUS - 150), &mut output)
            .unwrap();
        assert_eq!(
            first_result.pts_anchor.unwrap().extended_pts_90khz,
            PTS_MODULUS - 150
        );
        let second_result = decoder.push_packet(&second, Some(0), &mut output).unwrap();
        assert_eq!(
            second_result.pts_anchor,
            Some(PtsAnchor {
                sample: 80,
                extended_pts_90khz: PTS_MODULUS,
            })
        );
        assert_eq!(second_result.pts_deviation_720khz, 0);
    }

    #[test]
    fn rejects_truncation_and_malformed_header_fields() {
        for length in 0..HEADER_LEN {
            assert_eq!(
                PacketHeader::parse(&[0; HEADER_LEN][..length]),
                Err(Error::TruncatedHeader { actual: length })
            );
        }
        assert_eq!(
            PacketHeader::parse(&[0x80, 1, 0, 4, 0, 1, 0]),
            Err(Error::NotLpcmSubstream { substream_id: 0x80 })
        );
        assert_eq!(
            PacketHeader::parse(&[0xa0, 1, 0, 4, 0x20, 1, 0]),
            Err(Error::ReservedHeaderBits)
        );
        assert_eq!(
            PacketHeader::parse(&[0xa0, 1, 0, 4, 0, 9, 0]),
            Err(Error::ReservedHeaderBits)
        );
    }

    #[test]
    fn rejects_each_unsupported_format_axis() {
        for (format, quantization, rate, channels) in [
            (0x41, 1, 0, 2),
            (0x11, 0, 1, 2),
            (0x00, 0, 0, 1),
            (0x02, 0, 0, 3),
        ] {
            let payload = [0xa0, 1, 0, 4, 0, format, 0];
            assert_eq!(
                PacketHeader::parse(&payload),
                Err(Error::UnsupportedFormat {
                    quantization_code: quantization,
                    sample_rate_code: rate,
                    channels,
                })
            );
        }
    }

    #[test]
    fn rejects_dynamic_format_change_before_subset_validation() {
        let audio = patterned_audio(160);
        let first = packet(&audio[..320], 0, 0);
        let mut second = packet(&audio[320..], 0, 1);
        second[5] = 0x41;
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = vec![0; 320];
        decoder.push_packet(&first, None, &mut output).unwrap();
        assert_eq!(
            decoder.push_packet(&second, None, &mut output),
            Err(Error::FormatChanged {
                quantization_code: 1,
                sample_rate_code: 0,
                channels: 2,
            })
        );
    }

    #[test]
    fn synchronizing_packet_requires_a_pointer_inside_the_payload() {
        let audio = patterned_audio(80);
        for pointer in [0_u16, 3, 324, u16::MAX] {
            let mut payload = packet(&audio, 0, 0);
            payload[2..4].copy_from_slice(&pointer.to_be_bytes());
            assert_eq!(
                Decoder::new(0)
                    .unwrap()
                    .push_packet(&payload, None, &mut [0; 320]),
                Err(Error::InvalidFirstAccessUnitPointer { pointer })
            );
        }
        let payload = packet(&audio, audio.len(), 0);
        assert_eq!(
            Decoder::new(0)
                .unwrap()
                .push_packet(&payload, None, &mut [0; 320]),
            Err(Error::NoInitialAccessUnit)
        );
    }

    #[test]
    fn synchronizing_packet_reports_a_wrong_count_without_rejecting() {
        let audio = patterned_audio(80);
        let mut payload = packet(&audio, 0, 0);
        payload[1] = 2;
        let mut output = [0; 320];
        let result = Decoder::new(0)
            .unwrap()
            .push_packet(&payload, None, &mut output)
            .unwrap();
        assert_eq!(result.bytes_written, 320);
        assert_eq!(
            result.header_disagreement,
            Some(HeaderDisagreement {
                expected_first_access_unit_pointer: 4,
                expected_access_unit_count: 1,
            })
        );
        assert_eq!(output.to_vec(), expected_little_endian(&audio));
    }

    #[test]
    fn rejects_stream_switch_and_out_of_range_pts() {
        let audio = patterned_audio(80);
        let mut payload = packet(&audio, 0, 0);
        payload[0] = 0xa1;
        assert_eq!(
            Decoder::new(0)
                .unwrap()
                .push_packet(&payload, None, &mut [0; 320]),
            Err(Error::UnexpectedSubstream {
                expected: 0xa0,
                actual: 0xa1,
            })
        );
        payload[0] = 0xa0;
        assert_eq!(
            Decoder::new(0)
                .unwrap()
                .push_packet(&payload, Some(PTS_MODULUS), &mut [0; 320]),
            Err(Error::PtsOutOfRange {
                pts_90khz: PTS_MODULUS,
            })
        );
    }

    #[test]
    fn output_exhaustion_changes_neither_output_nor_decoder() {
        let audio = patterned_audio(80);
        let payload = packet(&audio, 0, 0);
        let mut decoder = Decoder::new(0).unwrap();
        let original_decoder = decoder;
        let mut short = [0x5a; 319];
        assert_eq!(
            decoder.push_packet(&payload, Some(7), &mut short),
            Err(Error::OutputTooSmall {
                required: 320,
                available: 319,
            })
        );
        assert_eq!(short, [0x5a; 319]);
        assert_eq!(decoder, original_decoder);

        let mut output = [0; 320];
        assert!(decoder.push_packet(&payload, Some(7), &mut output).is_ok());
    }

    #[test]
    fn detects_incomplete_sample_group_only_at_finish() {
        let audio = vec![0; 321];
        let payload = packet(&audio, 0, 0);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = [0; 320];
        decoder.push_packet(&payload, None, &mut output).unwrap();
        assert_eq!(
            decoder.finish(),
            Err(Error::IncompleteSampleGroup { bytes: 1 })
        );
    }

    #[test]
    fn accepts_a_boundaryless_continuation_packet() {
        let audio = patterned_audio(160);
        let first = packet(&audio[..319], 0, 0);
        let continuation = packet(&audio[319..320], 1, 0);
        let final_packet = packet(&audio[320..], 0, 1);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = [0; 320];

        let first_result = decoder.push_packet(&first, None, &mut output).unwrap();
        assert_eq!(first_result.bytes_written, 316);
        let continuation_result = decoder
            .push_packet(&continuation, None, &mut output)
            .unwrap();
        assert_eq!(continuation_result.bytes_written, 4);
        assert_eq!(continuation_result.header_disagreement, None);
        let final_result = decoder
            .push_packet(&final_packet, None, &mut output)
            .unwrap();
        assert_eq!(final_result.bytes_written, 320);
        assert_eq!(final_result.header_disagreement, None);
        assert_eq!(decoder.finish(), Ok(()));
    }

    /// `FFmpeg` 8.1.1's `dvd` muxer writes the same header on every packet:
    /// pointer 4, count 7, frame number 12. Its PTS values fall on its own
    /// 1024-sample input boundaries rather than on DVD audio frames. The
    /// packet sizes below are the ones it produced for a 48 kHz stereo input.
    #[test]
    fn decodes_ffmpeg_static_headers_and_off_boundary_pts() {
        let sizes = [2008, 2016, 2016, 2016, 2016, 2016, 2016, 2016, 2016];
        let total: usize = sizes.iter().sum();
        let audio = patterned_audio(total / 4);
        let expected = expected_little_endian(&audio);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = vec![0; 2048];
        let mut produced = Vec::new();
        let mut offset = 0;
        for (index, size) in sizes.iter().enumerate() {
            let payload = raw_packet(7, 4, 12, &audio[offset..offset + size]);
            let pts = match index {
                0 => Some(45_000),
                8 => Some(45_000 + 4096 * 15 / 8),
                _ => None,
            };
            let result = decoder.push_packet(&payload, pts, &mut output).unwrap();
            produced.extend_from_slice(&output[..result.bytes_written]);
            match index {
                0 => {
                    assert_eq!(result.header_disagreement, None);
                    assert_eq!(result.pts_anchor.unwrap().sample, 0);
                }
                8 => {
                    let anchor = result.pts_anchor.unwrap();
                    assert_eq!(anchor.sample, 4096);
                    assert_eq!(result.pts_deviation_720khz, 0);
                    assert_eq!(result.first_sample, 4030);
                    assert_eq!(
                        result.header_disagreement,
                        Some(HeaderDisagreement {
                            expected_first_access_unit_pointer: 204,
                            expected_access_unit_count: 6,
                        })
                    );
                }
                _ => assert!(result.header_disagreement.is_some()),
            }
            offset += size;
        }
        assert_eq!(produced, expected);
        assert_eq!(decoder.finish(), Ok(()));
    }

    #[test]
    fn reports_sub_sample_pts_deviation_inside_the_packet() {
        let audio = patterned_audio(160);
        let first = packet(&audio[..320], 0, 0);
        let second = packet(&audio[320..], 0, 1);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = [0; 320];
        decoder
            .push_packet(&first, Some(1000), &mut output)
            .unwrap();
        let result = decoder
            .push_packet(&second, Some(1151), &mut output)
            .unwrap();
        assert_eq!(
            result.pts_anchor,
            Some(PtsAnchor {
                sample: 81,
                extended_pts_90khz: 1151,
            })
        );
        assert_eq!(result.pts_deviation_720khz, -7);
        assert_eq!(result.first_timestamp.unwrap().whole_90khz(), 1150);
    }

    #[test]
    fn rejects_backward_pts_without_publishing_output() {
        let audio = patterned_audio(160);
        let first = packet(&audio[..320], 0, 0);
        let second = packet(&audio[320..], 0, 1);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = [0; 320];
        decoder
            .push_packet(&first, Some(1000), &mut output)
            .unwrap();
        let original_decoder = decoder;
        output.fill(0x44);
        assert_eq!(
            decoder.push_packet(&second, Some(900), &mut output),
            Err(Error::PtsMovedBackward {
                previous_raw: 1000,
                current_raw: 900,
            })
        );
        assert_eq!(output, [0x44; 320]);
        assert_eq!(decoder, original_decoder);
    }

    #[test]
    fn rejects_pts_on_a_packet_without_audio_bytes() {
        let audio = patterned_audio(80);
        let first = packet(&audio, 0, 0);
        let empty = packet(&[], 0, 1);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = [0; 320];
        decoder
            .push_packet(&first, Some(1000), &mut output)
            .unwrap();
        assert_eq!(
            decoder.push_packet(&empty, Some(1150), &mut output),
            Err(Error::PtsWithoutSamples)
        );
        assert!(decoder.push_packet(&empty, None, &mut output).is_ok());
    }

    #[test]
    fn arithmetic_overflow_is_transactional() {
        let audio = patterned_audio(80);
        let payload = packet(&audio, 0, 0);
        let mut decoder = Decoder::new(0).unwrap();
        decoder.initialized = true;
        decoder.format_code = Some(FormatCode {
            quantization: 0,
            sample_rate: 0,
            channels: 2,
        });
        decoder.stream_bytes = u64::MAX - (u64::MAX % BYTES_PER_ACCESS_UNIT);
        let original_decoder = decoder;
        let mut output = [0x33; 320];
        assert_eq!(
            decoder.push_packet(&payload, None, &mut output),
            Err(Error::ArithmeticOverflow)
        );
        assert_eq!(output, [0x33; 320]);
        assert_eq!(decoder, original_decoder);
    }

    #[test]
    fn timestamp_errors_are_transactional() {
        let audio = patterned_audio(160);
        let first = packet(&audio[..320], 0, 0);
        let second = packet(&audio[320..], 0, 1);
        let mut decoder = Decoder::new(0).unwrap();
        let mut output = [0; 320];
        decoder
            .push_packet(&first, Some(1000), &mut output)
            .unwrap();
        let original_decoder = decoder;
        output.fill(0x66);
        assert_eq!(
            decoder.push_packet(&second, Some(1300), &mut output),
            Err(Error::TimestampDiscontinuity {
                extended_pts_90khz: 1300,
                sample: 160,
                first_sample: 80,
                last_sample: 159,
            })
        );
        assert_eq!(output, [0x66; 320]);
        assert_eq!(decoder, original_decoder);
    }
}
