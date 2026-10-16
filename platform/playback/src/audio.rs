//! DVD audio routing and PCM output. See `docs/DVD_FORMATS.md` and `docs/AC3.md`.
use crate::mp2_audio::Mp2PacketStream;
use dvd_p4_ac3::{AudioFormat, Decoder, FrameHeader, MixMetadata, Workspace};
use dvd_p4_dts::{
    CodedSubframe, CoreHeader, DvdFrameAssembler, Frame as DtsFrame, MAX_PRIMARY_CHANNELS,
    PacketError as DtsPacketError, PredictionState, Sample as DtsSample, SubframeSideInfo,
    Synthesis,
};
use dvd_p4_dvd_ifo::{AudioCodec, AudioStream};
use dvd_p4_dvd_lpcm::Decoder as LpcmDecoder;
use dvd_p4_mp2::{Decoder as Mp2Decoder, SAMPLES_PER_FRAME, Workspace as Mp2Workspace};
use dvd_p4_mpeg_ps::MAX_UNIT_BYTES;
use std::{io, time::Instant};

/// Fold interleaved DVD LPCM channels into the first two channels of the same
/// buffer. The source order is FL, FR, FC, LFE, SL, SR, BL, BR. Each output
/// uses its front channel, shared center and LFE, and same-side surrounds.
/// Fixed-point weights keep the result inside the source sample range.
///
/// # Panics
/// Panics if the buffer cannot hold the input or stereo output, or if the
/// caller supplies a channel count outside one to eight.
pub fn fold_lpcm_stereo(samples: &mut [u8], frames: usize, channels: u8, bits: u8) {
    assert!((1..=8).contains(&channels));
    let sample_bytes = if bits == 16 { 2 } else { 3 };
    let source_frame_bytes = usize::from(channels) * sample_bytes;
    let target_frame_bytes = 2 * sample_bytes;
    assert!(samples.len() >= frames * source_frame_bytes);
    if channels == 1 {
        assert!(samples.len() >= frames * target_frame_bytes);
        for frame in (0..frames).rev() {
            let source = frame * sample_bytes;
            let target = frame * target_frame_bytes;
            let mut value = [0; 3];
            value[..sample_bytes].copy_from_slice(&samples[source..source + sample_bytes]);
            samples[target..target + sample_bytes].copy_from_slice(&value[..sample_bytes]);
            samples[target + sample_bytes..target + target_frame_bytes]
                .copy_from_slice(&value[..sample_bytes]);
        }
        return;
    }
    for frame in 0..frames {
        let start = frame * source_frame_bytes;
        let mut values = [0_i32; 8];
        for (channel, value) in values.iter_mut().enumerate().take(usize::from(channels)) {
            let at = start + channel * sample_bytes;
            *value = if sample_bytes == 2 {
                i32::from(i16::from_le_bytes([samples[at], samples[at + 1]]))
            } else {
                i32::from_le_bytes([
                    samples[at],
                    samples[at + 1],
                    samples[at + 2],
                    if samples[at + 2] & 0x80 == 0 { 0 } else { 0xff },
                ])
            };
        }
        for side in 0..2 {
            let mut sum = i64::from(values[side.min(usize::from(channels) - 1)]) * 16_384;
            let mut weight = 16_384_i64;
            for (channel, gain) in [
                (2, 11_585),
                (3, 4_096),
                (4 + side, 8_192),
                (6 + side, 8_192),
            ] {
                if channel < usize::from(channels) {
                    sum += i64::from(values[channel]) * gain;
                    weight += gain;
                }
            }
            let mut mixed =
                i32::try_from(sum / weight).unwrap_or(if sum < 0 { i32::MIN } else { i32::MAX });
            let limit = if bits == 16 { 32_767 } else { 8_388_607 };
            mixed = mixed.clamp(-limit - 1, limit);
            if bits == 20 {
                mixed &= !15;
            }
            let at = frame * target_frame_bytes + side * sample_bytes;
            let bytes = mixed.to_le_bytes();
            samples[at..at + sample_bytes].copy_from_slice(&bytes[..sample_bytes]);
        }
    }
}

#[cfg(test)]
mod lpcm_fold_tests {
    use super::fold_lpcm_stereo;

    #[test]
    fn center_channel_reaches_both_stereo_sides() {
        let mut pcm = [0_u8; 12];
        pcm[4..6].copy_from_slice(&16_384_i16.to_le_bytes());
        fold_lpcm_stereo(&mut pcm, 1, 6, 16);
        let left = i16::from_le_bytes([pcm[0], pcm[1]]);
        let right = i16::from_le_bytes([pcm[2], pcm[3]]);
        assert!(left > 0);
        assert_eq!(left, right);
    }

    #[test]
    fn mono_expands_and_twenty_bit_fold_keeps_low_nibble_zero() {
        let mut mono = [0x34, 0x12, 0, 0, 0, 0, 0, 0];
        fold_lpcm_stereo(&mut mono, 2, 1, 16);
        assert_eq!(mono, [0x34, 0x12, 0x34, 0x12, 0, 0, 0, 0]);

        let mut pcm = [0_u8; 36];
        pcm[6..9].copy_from_slice(&[0, 0, 0x40]);
        fold_lpcm_stereo(&mut pcm, 1, 6, 20);
        assert_eq!(pcm[0] & 15, 0);
        assert_eq!(pcm[3] & 15, 0);
        assert_eq!(&pcm[..3], &pcm[3..6]);
    }
}

/// Codec-independent metadata for 48 kHz S16LE samples.
#[derive(Clone, Copy, Debug)]
pub struct AudioOutput {
    pub first_sample: u64,
    pub sample_frames: usize,
    pub first_tick_720khz: u64,
}
fn invalid(message: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{message:?}"))
}

enum Codec {
    Lpcm(LpcmDecoder, Vec<u8>),
    Ac3(Box<Ac3Packets>),
    Dts(Box<DtsPackets>),
    Mp2(Box<Mp2Packets>),
}
pub struct Audio {
    selected: AudioStream,
    codec: Codec,
    output_channels: u8,
    expanded: Vec<u8>,
}
impl Audio {
    /// Returns the selected DVD audio stream.
    #[must_use]
    pub const fn stream(&self) -> AudioStream {
        self.selected
    }

    /// Sample rate of the selected PCM output.
    #[must_use]
    pub fn sample_rate_hz(&self) -> u32 {
        self.selected
            .lpcm
            .map_or(48_000, |format| format.sample_rate_hz)
    }
    #[cfg(test)]
    /// # Errors
    /// Rejects unsupported stream configuration.
    pub fn new(selected: AudioStream) -> io::Result<Self> {
        Self::with_channels(selected, 2)
    }
    /// # Errors
    /// Rejects unsupported streams, channel counts, or failed storage allocation.
    pub fn with_channels(selected: AudioStream, output_channels: u8) -> io::Result<Self> {
        if !matches!(output_channels, 2 | 6) {
            return Err(invalid("output channels"));
        }
        let max_source_channels = if matches!(selected.codec, AudioCodec::Dts | AudioCodec::Lpcm) {
            8
        } else {
            6
        };
        if selected.stream_number > 7 || !(1..=max_source_channels).contains(&selected.channels) {
            return Err(invalid("audio stream number"));
        }
        let codec = match selected.codec {
            AudioCodec::Lpcm => Codec::Lpcm(
                LpcmDecoder::new(selected.stream_number).map_err(invalid)?,
                vec![0; MAX_UNIT_BYTES * 2 + 48],
            ),
            AudioCodec::Ac3 => Codec::Ac3(Box::new(Ac3Packets::new(
                selected.channels,
                output_channels,
            )?)),
            AudioCodec::Dts => Codec::Dts(Box::new(DtsPackets::new(
                selected.stream_number,
                selected.channels,
                output_channels,
            )?)),
            AudioCodec::Mp2 => Codec::Mp2(Box::new(Mp2Packets::new(
                selected.channels,
                output_channels,
            )?)),
        };
        Ok(Self {
            selected,
            codec,
            output_channels,
            expanded: if selected.codec == AudioCodec::Lpcm {
                vec![0; (MAX_UNIT_BYTES * 2 + 48) * 3]
            } else {
                Vec::new()
            },
        })
    }
    /// # Errors
    /// Rejects malformed media or a failed output callback.
    /// Returns LPCM header disagreement count. Unselected streams are ignored.
    /// A failure is fatal for this selection; earlier complete frames may have
    /// been delivered. The caller creates fresh state after a seek or error.
    pub fn push(
        &mut self,
        payload: &[u8],
        pts: Option<u64>,
        mut emit: impl FnMut(AudioOutput, &[u8]) -> io::Result<()>,
    ) -> io::Result<u64> {
        let id = *payload
            .first()
            .ok_or_else(|| invalid("empty private_stream_1"))?;
        if id != self.selected.substream_id() {
            return Ok(0);
        }
        match &mut self.codec {
            Codec::Lpcm(decoder, pcm) => {
                let format = dvd_p4_dvd_lpcm::PacketHeader::parse(payload)
                    .map_err(invalid)?
                    .format;
                if format.channels != self.selected.channels
                    || self.selected.lpcm.is_some_and(|expected| {
                        format.sample_rate_hz != expected.sample_rate_hz
                            || format.bits_per_sample != expected.bits_per_sample
                    })
                {
                    return Err(invalid("LPCM PES format differs from IFO"));
                }
                let output = decoder.push_packet(payload, pts, pcm).map_err(invalid)?;
                if output.bytes_written != 0 {
                    let sample_bytes = if format.bits_per_sample == 16 { 2 } else { 3 };
                    let source_frame_bytes = format.output_frame_bytes();
                    let output_frame_bytes = usize::from(self.output_channels) * sample_bytes;
                    let samples = if format.channels == self.output_channels {
                        &pcm[..output.bytes_written]
                    } else if self.output_channels == 2 {
                        let required = output.sample_frames * output_frame_bytes;
                        let work_len = output.bytes_written.max(required);
                        self.expanded[..output.bytes_written]
                            .copy_from_slice(&pcm[..output.bytes_written]);
                        fold_lpcm_stereo(
                            &mut self.expanded[..work_len],
                            output.sample_frames,
                            format.channels,
                            format.bits_per_sample,
                        );
                        &self.expanded[..required]
                    } else {
                        let required = output.sample_frames * output_frame_bytes;
                        for (index, source) in pcm[..output.bytes_written]
                            .chunks_exact(source_frame_bytes)
                            .enumerate()
                        {
                            let target = &mut self.expanded
                                [index * output_frame_bytes..(index + 1) * output_frame_bytes];
                            target.fill(0);
                            let copy_channels =
                                usize::from(format.channels.min(self.output_channels));
                            target[..copy_channels * sample_bytes]
                                .copy_from_slice(&source[..copy_channels * sample_bytes]);
                            if format.channels == 1 {
                                target[sample_bytes..sample_bytes * 2]
                                    .copy_from_slice(&source[..sample_bytes]);
                            }
                        }
                        &self.expanded[..required]
                    };
                    emit(
                        AudioOutput {
                            first_sample: output.first_sample,
                            sample_frames: output.sample_frames,
                            first_tick_720khz: output
                                .first_timestamp
                                .ok_or_else(|| invalid("LPCM has no initial PTS"))?
                                .ticks_720khz(),
                        },
                        samples,
                    )?;
                }
                Ok(u64::from(output.header_disagreement.is_some()))
            }
            Codec::Ac3(decoder) => {
                decoder.push(payload, pts, &mut emit)?;
                Ok(0)
            }
            Codec::Dts(decoder) => {
                decoder.push(payload, pts, &mut emit)?;
                Ok(0)
            }
            Codec::Mp2(_) => Ok(0),
        }
    }

    /// Routes a selected MPEG audio PES payload to MP2 PCM.
    /// # Errors
    /// Rejects malformed frames, timestamps, or failed output delivery.
    pub fn push_mpeg(
        &mut self,
        stream_id: u8,
        payload: &[u8],
        pts: Option<u64>,
        mut emit: impl FnMut(AudioOutput, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.selected.codec != AudioCodec::Mp2 || stream_id != self.selected.substream_id() {
            return Ok(());
        }
        if let Codec::Mp2(decoder) = &mut self.codec {
            decoder.push(payload, pts, &mut emit)
        } else {
            Err(invalid("MP2 route without decoder"))
        }
    }
    /// A selected chapter range can end within a coded frame. Discard only that
    /// bounded tail when the caller explicitly identifies a cut selection.
    /// # Errors
    /// Rejects an incomplete final audio unit unless the selection was cut.
    pub fn finish(&self, cut_selection: bool) -> io::Result<usize> {
        match &self.codec {
            Codec::Lpcm(decoder, _) => {
                decoder.finish().map_err(invalid)?;
                Ok(0)
            }
            Codec::Ac3(decoder) if decoder.filled != 0 && !cut_selection => {
                Err(invalid("incomplete final AC-3 frame"))
            }
            Codec::Ac3(decoder) => Ok(decoder.filled),
            Codec::Dts(decoder) if cut_selection => Ok(decoder.packets.pending_bytes()),
            Codec::Dts(decoder) => {
                decoder.packets.finish().map_err(invalid)?;
                Ok(0)
            }
            Codec::Mp2(decoder) => decoder.packets.finish(cut_selection),
        }
    }
}

struct Mp2Packets {
    packets: Mp2PacketStream,
    decoder: Box<Mp2Decoder>,
    work: Box<Mp2Workspace>,
    native: Vec<f32>,
    pcm: Vec<u8>,
    source_channels: usize,
    output_channels: usize,
}

impl Mp2Packets {
    fn new(channels: u8, output_channels: u8) -> io::Result<Self> {
        let mut native = Vec::new();
        native
            .try_reserve_exact(SAMPLES_PER_FRAME * 2)
            .map_err(io::Error::other)?;
        native.resize(SAMPLES_PER_FRAME * 2, 0.0);
        let mut pcm = Vec::new();
        pcm.try_reserve_exact(SAMPLES_PER_FRAME * usize::from(output_channels) * 2)
            .map_err(io::Error::other)?;
        pcm.resize(SAMPLES_PER_FRAME * usize::from(output_channels) * 2, 0);
        Ok(Self {
            packets: Mp2PacketStream::new(channels)?,
            decoder: Box::new(Mp2Decoder::new()),
            work: Box::new(Mp2Workspace::default()),
            native,
            pcm,
            source_channels: usize::from(channels),
            output_channels: usize::from(output_channels),
        })
    }

    #[allow(clippy::cast_possible_truncation)]
    fn push(
        &mut self,
        payload: &[u8],
        pts: Option<u64>,
        emit: &mut impl FnMut(AudioOutput, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let Self {
            packets,
            decoder,
            work,
            native,
            pcm,
            source_channels,
            output_channels,
        } = self;
        packets.push_packet(payload, pts, |frame, start| {
            decoder.decode_frame(frame, native, work).map_err(invalid)?;
            let Some(start) = start else {
                return Ok(());
            };
            for (index, samples) in native[..SAMPLES_PER_FRAME * *source_channels]
                .chunks_exact(*source_channels)
                .enumerate()
            {
                for channel in 0..*output_channels {
                    let value = match channel {
                        0 => samples[0],
                        1 => *samples.get(1).unwrap_or(&samples[0]),
                        _ => 0.0,
                    };
                    let quantized = (value * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                    let at = (index * *output_channels + channel) * 2;
                    pcm[at..at + 2].copy_from_slice(&quantized.to_le_bytes());
                }
            }
            emit(
                AudioOutput {
                    first_sample: start.first_sample,
                    sample_frames: SAMPLES_PER_FRAME,
                    first_tick_720khz: start.first_tick_720khz,
                },
                pcm,
            )
        })
    }
}

/// DVD DTS Core packet assembly and scalar PCM conversion.
struct DtsPackets {
    packets: Box<DtsPacketStream>,
    synth: Box<Synthesis>,
    prediction: Box<PredictionState>,
    work: DtsWorkspace,
    pcm: Vec<u8>,
    source_channels: u8,
    output_channels: u8,
}

/// The first sample and clock tick of one assembled DTS Core frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DtsFrameStart {
    pub first_sample: u64,
    pub first_tick_720khz: u64,
}

/// Reassemble DVD DTS frames and track their shared 48 kHz sample clock.
/// The caller supplies encoded-frame storage and owns PCM decode storage.
pub struct DtsPacketStream<B = [u8; dvd_p4_dts::MAX_FRAME_LEN]> {
    assembler: DvdFrameAssembler<B>,
    anchor: Option<u64>,
    sample: u64,
}

impl DtsPacketStream {
    /// Select a DVD DTS stream with inline encoded-frame storage.
    /// # Errors
    /// Rejects a stream number outside `0..=7`.
    pub fn new(stream: u8) -> io::Result<Self> {
        Ok(Self::with_assembler(
            DvdFrameAssembler::new(stream).map_err(invalid)?,
        ))
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> DtsPacketStream<B> {
    /// Use a DVD DTS assembler with caller-owned encoded-frame storage.
    #[must_use]
    pub fn with_assembler(assembler: DvdFrameAssembler<B>) -> Self {
        Self {
            assembler,
            anchor: None,
            sample: 0,
        }
    }

    /// Number of encoded bytes retained from a partial Core frame.
    #[must_use]
    pub fn pending_bytes(&self) -> usize {
        self.assembler.pending_bytes()
    }

    /// Reject a partial final Core frame.
    /// # Errors
    /// Reports a trailing partial frame.
    pub fn finish(&self) -> Result<(), DtsPacketError<()>> {
        self.assembler.finish()
    }

    /// Start a new selection with an empty frame and sample clock.
    pub fn reset(&mut self) {
        self.assembler.reset();
        self.anchor = None;
        self.sample = 0;
    }

    /// Reassemble a DVD packet and deliver each frame with its sample clock.
    /// The callback returns the number of decoded sample frames.
    /// # Errors
    /// Rejects invalid packets, timestamps, sample counts, and callback errors.
    pub fn push_packet(
        &mut self,
        payload: &[u8],
        pts_90khz: Option<u64>,
        mut emit: impl FnMut(DtsFrame<'_>, DtsFrameStart) -> io::Result<usize>,
    ) -> Result<(), DtsPacketError<io::Error>> {
        let Self {
            assembler,
            anchor,
            sample,
        } = self;
        assembler.push_packet(payload, pts_90khz, |frame, frame_pts| {
            let start = DtsFrameStart {
                first_sample: *sample,
                first_tick_720khz: dts_timestamp(anchor, *sample, frame_pts)?,
            };
            let frames = emit(frame, start)?;
            *sample = sample
                .checked_add(u64::try_from(frames).map_err(invalid)?)
                .ok_or_else(|| invalid("DTS audio sample overflow"))?;
            Ok(())
        })
    }
}

struct DtsWorkspace {
    coded: Box<CodedSubframe>,
    subbands: Box<[[[DtsSample; 32]; 32]; MAX_PRIMARY_CHANNELS]>,
    primary: Box<[DtsSample; 1024 * MAX_PRIMARY_CHANNELS]>,
    lfe: Box<[DtsSample; 1024]>,
}

fn dts_array<T: Clone, const N: usize>(value: T) -> io::Result<Box<[T; N]>> {
    let mut values = Vec::new();
    values.try_reserve_exact(N).map_err(io::Error::other)?;
    values.resize(N, value);
    values
        .into_boxed_slice()
        .try_into()
        .map_err(|_| invalid("DTS workspace length"))
}

impl DtsWorkspace {
    fn new() -> io::Result<Self> {
        Ok(Self {
            coded: Box::new(CodedSubframe::empty()),
            subbands: dts_array([[0.0; 32]; 32])?,
            primary: dts_array(0.0)?,
            lfe: dts_array(0.0)?,
        })
    }
}

impl DtsPackets {
    fn new(stream: u8, source_channels: u8, output_channels: u8) -> io::Result<Self> {
        if !(1..=8).contains(&source_channels) {
            return Err(invalid("DTS Core IFO channel count"));
        }
        let mut pcm = Vec::new();
        pcm.try_reserve_exact(4096 * usize::from(output_channels) * 2)
            .map_err(io::Error::other)?;
        pcm.resize(4096 * usize::from(output_channels) * 2, 0);
        Ok(Self {
            packets: Box::new(DtsPacketStream::new(stream)?),
            synth: Box::new(Synthesis::new()),
            prediction: Box::new(PredictionState::new()),
            work: DtsWorkspace::new()?,
            pcm,
            source_channels,
            output_channels,
        })
    }

    fn push(
        &mut self,
        payload: &[u8],
        pts: Option<u64>,
        emit: &mut impl FnMut(AudioOutput, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let Self {
            packets,
            synth,
            prediction,
            work,
            pcm,
            source_channels,
            output_channels,
        } = self;
        packets
            .push_packet(payload, pts, |frame, start| {
                let mut storage = DtsDecodeStorage {
                    coded: &mut work.coded,
                    subbands: &mut work.subbands,
                    primary: &mut work.primary[..],
                    lfe: &mut work.lfe[..],
                };
                let mut profile = DtsDecodeProfile::default();
                let samples = decode_dts_frame(
                    frame.bytes,
                    synth,
                    prediction,
                    &mut storage,
                    pcm,
                    *source_channels,
                    *output_channels,
                    &mut profile,
                )?;
                emit(
                    AudioOutput {
                        first_sample: start.first_sample,
                        sample_frames: samples,
                        first_tick_720khz: start.first_tick_720khz,
                    },
                    &pcm[..samples * usize::from(*output_channels) * 2],
                )?;
                Ok(samples)
            })
            .map_err(|error| match error {
                DtsPacketError::Sink(error) => error,
                other => invalid(other),
            })
    }
}

/// Resolve the exact 720 kHz time for the next 48 kHz Core sample.
///
/// # Errors
/// Validates the initial PTS, continuity, and 720 kHz time bounds.
pub fn dts_timestamp(anchor: &mut Option<u64>, sample: u64, pts: Option<u64>) -> io::Result<u64> {
    const MODULUS: u64 = 1 << 33;
    if pts.is_some_and(|raw| raw >= MODULUS) {
        return Err(invalid("DTS PTS exceeds 33 bits"));
    }
    let elapsed = sample
        .checked_mul(15)
        .ok_or_else(|| invalid("DTS audio time overflow"))?;
    let base = if let Some(base) = *anchor {
        base
    } else {
        let base = pts.ok_or_else(|| invalid("DTS has no initial PTS"))? * 8;
        *anchor = Some(base);
        base
    };
    let tick = base
        .checked_add(elapsed)
        .ok_or_else(|| invalid("DTS audio time overflow"))?;
    if let Some(raw) = pts {
        let delta = raw.wrapping_sub((tick / 8) % MODULUS) & (MODULUS - 1);
        if delta > 1 && delta < MODULUS - 1 {
            return Err(invalid("DTS timestamp discontinuity"));
        }
    }
    Ok(tick)
}

/// Core channel labels in ETSI TS 102 114 V1.4.1, Table 5-4.
fn dts_primary_count(arrangement: u8) -> Option<usize> {
    [1, 2, 2, 2, 2, 3, 3, 4, 4, 5, 6, 6, 6, 7, 8, 8]
        .get(usize::from(arrangement))
        .copied()
}

#[allow(clippy::cast_possible_truncation)]
const DTS_SPLIT: DtsSample = core::f64::consts::FRAC_1_SQRT_2 as DtsSample;

#[derive(Clone, Copy, Debug, PartialEq)]
struct DtsMix {
    left: DtsSample,
    right: DtsSample,
    center: DtsSample,
    surround_left: DtsSample,
    surround_right: DtsSample,
    mono: bool,
}

#[allow(clippy::too_many_lines)] // The arrangement table maps every Core speaker position.
fn dts_mix(arrangement: u8, primary: &[DtsSample]) -> io::Result<DtsMix> {
    let count = dts_primary_count(arrangement).ok_or_else(|| invalid("DTS Core arrangement"))?;
    if primary.len() != count {
        return Err(invalid("DTS Core primary channel count"));
    }
    // ETSI TS 102 114 V1.4.1, Table 5-4 names the Core speakers.
    // This output matrix splits intermediate speakers at -3 dB per bus.
    let split = DTS_SPLIT;
    let mix = match arrangement {
        0 => DtsMix {
            left: primary[0],
            right: primary[0],
            center: primary[0],
            surround_left: 0.0,
            surround_right: 0.0,
            mono: true,
        },
        1..=4 => DtsMix {
            left: primary[0],
            right: primary[1],
            center: 0.0,
            surround_left: 0.0,
            surround_right: 0.0,
            mono: false,
        },
        5 => DtsMix {
            left: primary[1],
            right: primary[2],
            center: primary[0],
            surround_left: 0.0,
            surround_right: 0.0,
            mono: false,
        },
        6 => DtsMix {
            left: primary[0],
            right: primary[1],
            center: 0.0,
            surround_left: primary[2],
            surround_right: primary[2],
            mono: false,
        },
        7 => DtsMix {
            left: primary[1],
            right: primary[2],
            center: primary[0],
            surround_left: primary[3],
            surround_right: primary[3],
            mono: false,
        },
        8 => DtsMix {
            left: primary[0],
            right: primary[1],
            center: 0.0,
            surround_left: primary[2],
            surround_right: primary[3],
            mono: false,
        },
        9 => DtsMix {
            left: primary[1],
            right: primary[2],
            center: primary[0],
            surround_left: primary[3],
            surround_right: primary[4],
            mono: false,
        },
        10 => DtsMix {
            left: primary[2] + primary[0] * split,
            right: primary[3] + primary[1] * split,
            center: (primary[0] + primary[1]) * split,
            surround_left: primary[4],
            surround_right: primary[5],
            mono: false,
        },
        11 => DtsMix {
            left: primary[1],
            right: primary[2],
            center: primary[0] + primary[5] * split,
            surround_left: primary[3],
            surround_right: primary[4],
            mono: false,
        },
        12 => DtsMix {
            left: primary[2],
            right: primary[3],
            center: primary[0],
            surround_left: primary[4] + primary[1] * split,
            surround_right: primary[5] + primary[1] * split,
            mono: false,
        },
        13 => DtsMix {
            left: primary[3] + primary[0] * split,
            right: primary[4] + primary[2] * split,
            center: primary[1] + (primary[0] + primary[2]) * split,
            surround_left: primary[5],
            surround_right: primary[6],
            mono: false,
        },
        14 => DtsMix {
            left: primary[2] + primary[0] * split,
            right: primary[3] + primary[1] * split,
            center: (primary[0] + primary[1]) * split,
            surround_left: (primary[4] + primary[5]) * split,
            surround_right: (primary[6] + primary[7]) * split,
            mono: false,
        },
        15 => DtsMix {
            left: primary[3] + primary[0] * split,
            right: primary[4] + primary[2] * split,
            center: primary[1] + (primary[0] + primary[2]) * split,
            surround_left: primary[5] + primary[6] * split,
            surround_right: primary[7] + primary[6] * split,
            mono: false,
        },
        _ => return Err(invalid("DTS Core arrangement")),
    };
    Ok(mix)
}

/// Caller-owned Core workspace. Storage must survive across adjacent frames.
pub struct DtsDecodeStorage<'a> {
    pub coded: &'a mut CodedSubframe,
    pub subbands: &'a mut [[[DtsSample; 32]; 32]; MAX_PRIMARY_CHANNELS],
    pub primary: &'a mut [DtsSample],
    pub lfe: &'a mut [DtsSample],
}

/// Elapsed Core decode phases in microseconds for platform profiling.
#[derive(Clone, Copy, Debug, Default)]
pub struct DtsDecodeProfile {
    pub header_us: u64,
    pub parse_us: u64,
    pub dequantize_us: u64,
    pub reconstruction_us: u64,
    pub synthesis_us: u64,
    pub mix_us: u64,
}

/// Decode one 48 kHz DTS Core frame to interleaved S16LE PCM.
///
/// # Errors
/// Validates Core syntax, IFO channel agreement, and output storage size.
#[allow(clippy::too_many_lines)] // One frame has several subframes and one PCM output.
#[allow(clippy::too_many_arguments)] // One frame needs caller-owned codec state and output.
pub fn decode_dts_frame(
    frame: &[u8],
    synth: &mut Synthesis,
    prediction: &mut PredictionState,
    work: &mut DtsDecodeStorage<'_>,
    pcm: &mut [u8],
    source_channels: u8,
    output_channels: u8,
    profile: &mut DtsDecodeProfile,
) -> io::Result<usize> {
    let phase_started = Instant::now();
    let header = CoreHeader::parse(frame).map_err(invalid)?;
    if header.frame.sample_rate_hz != 48_000 || header.extension.is_some() {
        return Err(invalid("DTS Core rate or extension"));
    }
    let arrangement = header.frame.channel_arrangement;
    let expected = dts_primary_count(arrangement).ok_or_else(|| invalid("DTS Core arrangement"))?;
    let has_lfe = header.lfe_interpolation != 0;
    if usize::from(header.primary_channels) != expected
        || usize::from(source_channels) != expected + usize::from(has_lfe)
    {
        return Err(invalid("DTS Core channel arrangement differs from IFO"));
    }
    profile.header_us = profile
        .header_us
        .saturating_add(u64::try_from(phase_started.elapsed().as_micros()).unwrap_or(u64::MAX));
    prediction.start_frame(header.predictor_history);
    let mut bit_offset = header.subframe_bit_offset;
    let mut written = 0;
    let mut coded_written = 0;
    for subframe in 0..header.subframes {
        let phase_started = Instant::now();
        let side = SubframeSideInfo::parse_at(frame, &header, bit_offset).map_err(invalid)?;
        if side.partial_samples != 0 && subframe + 1 != header.subframes {
            return Err(invalid("DTS partial subsubframe is not final"));
        }
        work.coded
            .parse_into(frame, &header, &side)
            .map_err(invalid)?;
        profile.parse_us = profile
            .parse_us
            .saturating_add(u64::try_from(phase_started.elapsed().as_micros()).unwrap_or(u64::MAX));
        let dequantize_started = Instant::now();
        let coded = &*work.coded;
        bit_offset = coded.end_bit_offset;
        coded
            .dequantize_with_history(&header, &side, work.subbands, prediction)
            .map_err(invalid)?;
        profile.dequantize_us = profile.dequantize_us.saturating_add(
            u64::try_from(dequantize_started.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        profile.reconstruction_us = profile
            .reconstruction_us
            .saturating_add(u64::try_from(phase_started.elapsed().as_micros()).unwrap_or(u64::MAX));
        let phase_started = Instant::now();
        let padded_count = synth
            .synthesize(
                &header,
                side.subsubframes,
                work.subbands,
                &mut work.primary[..],
            )
            .map_err(invalid)?;
        if has_lfe
            && synth
                .synthesize_lfe(&header, coded, work.lfe)
                .map_err(invalid)?
                != padded_count
        {
            return Err(invalid("DTS LFE sample count"));
        }
        profile.synthesis_us = profile
            .synthesis_us
            .saturating_add(u64::try_from(phase_started.elapsed().as_micros()).unwrap_or(u64::MAX));
        let coded_count = padded_count
            - if side.partial_samples == 0 {
                0
            } else {
                (8 - usize::from(side.partial_samples)) * 32
            };
        coded_written += coded_count;
        if coded_written > header.frame.coded_samples_per_channel {
            return Err(invalid("DTS subframes exceed frame sample count"));
        }
        let count = if subframe + 1 == header.subframes {
            coded_count
                .checked_sub(usize::from(header.frame.termination_deficit))
                .ok_or_else(|| invalid("DTS termination deficit exceeds final subframe"))?
        } else {
            coded_count
        };
        let dialogue_gain =
            (10.0 as DtsSample).powf(DtsSample::from(header.dialogue_gain_db) / 20.0);
        let phase_started = Instant::now();
        for index in 0..count {
            let channels = usize::from(header.primary_channels);
            let primary = &work.primary[index * channels..(index + 1) * channels];
            let mix = dts_mix(arrangement, primary)?;
            let gain = dialogue_gain * DTS_SPLIT;
            let at = (written + index) * usize::from(output_channels) * 2;
            if output_channels == 2 {
                let has_center = matches!(arrangement, 5 | 7 | 9..=15);
                let has_surround = matches!(arrangement, 6..=15);
                let extra_front = matches!(arrangement, 10 | 13..=15);
                let extra_surround = matches!(arrangement, 12 | 14 | 15);
                let headroom = 1.0
                    + DtsSample::from(u8::from(has_center)) * DTS_SPLIT
                    + DtsSample::from(u8::from(has_surround)) * DTS_SPLIT
                    + DtsSample::from(u8::from(extra_front)) * DTS_SPLIT
                    + DtsSample::from(u8::from(extra_surround)) * DTS_SPLIT;
                let left = (mix.left
                    + if mix.mono {
                        0.0
                    } else {
                        mix.center * DTS_SPLIT
                    }
                    + mix.surround_left * DTS_SPLIT)
                    * gain
                    / headroom;
                let right = (mix.right
                    + if mix.mono {
                        0.0
                    } else {
                        mix.center * DTS_SPLIT
                    }
                    + mix.surround_right * DTS_SPLIT)
                    * gain
                    / headroom;
                dts_pcm16(left, &mut pcm[at..at + 2]);
                dts_pcm16(right, &mut pcm[at + 2..at + 4]);
            } else {
                for (speaker, value) in [
                    if mix.mono { 0.0 } else { mix.left * gain },
                    if mix.mono { 0.0 } else { mix.right * gain },
                    mix.center * gain,
                    if has_lfe {
                        work.lfe[index] * dialogue_gain
                    } else {
                        0.0
                    },
                    mix.surround_left * gain,
                    mix.surround_right * gain,
                ]
                .into_iter()
                .enumerate()
                {
                    dts_pcm16(value, &mut pcm[at + speaker * 2..at + speaker * 2 + 2]);
                }
            }
        }
        profile.mix_us = profile
            .mix_us
            .saturating_add(u64::try_from(phase_started.elapsed().as_micros()).unwrap_or(u64::MAX));
        written += count;
    }
    if coded_written != header.frame.coded_samples_per_channel
        || written != header.frame.samples_per_channel
    {
        return Err(invalid("DTS subframes do not fill frame"));
    }
    Ok(written)
}

fn dts_pcm16(value: DtsSample, output: &mut [u8]) {
    #[allow(clippy::cast_possible_truncation)]
    let value = value.round().clamp(-32768.0, 32767.0) as i16;
    output.copy_from_slice(&value.to_le_bytes());
}

/// Bounded DVD AC-3 packet assembly and PCM conversion.
pub struct Ac3Packets<W = Box<Workspace>, N = Vec<f32>, P = Vec<u8>> {
    decoder: Box<Decoder>,
    work: W,
    native: N,
    pcm: P,
    output_channels: u8,
    encoded: [u8; 3840],
    filled: usize,
    required: usize,
    synced: bool,
    anchor: Option<u64>,
    sample: u64,
    clock_sample: u64,
    clock_segment: bool,
    trim_frames: usize,
    channels: u8,
    #[cfg(feature = "ac3-profile")]
    convert_micros: u64,
    #[cfg(feature = "ac3-profile")]
    convert_frames: u64,
}
// Keep the decoder's overlap initialization off the caller's stack frame.
#[inline(never)]
fn allocate_decoder() -> Box<Decoder> {
    Box::new(Decoder::new())
}

impl Ac3Packets {
    fn new(channels: u8, output_channels: u8) -> io::Result<Self> {
        Self::with_workspace(channels, output_channels, Box::new(Workspace::default()))
    }
}
impl<W: core::ops::DerefMut<Target = Workspace>> Ac3Packets<W> {
    /// Uses platform-owned workspace. `channels` is the IFO source channel count;
    /// `output_channels` selects stereo or six-channel PCM.
    /// # Errors
    /// Rejects unsupported channel counts or a failed bounded allocation.
    #[inline(never)]
    pub fn with_workspace(channels: u8, output_channels: u8, work: W) -> io::Result<Self> {
        let mut native = Vec::new();
        native.try_reserve_exact(9216).map_err(io::Error::other)?;
        native.resize(9216, 0.0);
        let mut pcm = Vec::new();
        let pcm_len = 1536 * usize::from(output_channels) * 2;
        pcm.try_reserve_exact(pcm_len).map_err(io::Error::other)?;
        pcm.resize(pcm_len, 0);
        Self::with_storage(channels, output_channels, work, native, pcm)
    }
}
impl<W, N, P> Ac3Packets<W, N, P>
where
    W: core::ops::DerefMut<Target = Workspace>,
    N: AsMut<[f32]>,
    P: AsMut<[u8]>,
{
    /// Enables platform-supplied timing for AC-3 decode phases.
    #[cfg(feature = "ac3-profile")]
    pub fn set_profile_clock(&mut self, clock: fn() -> u64) {
        self.decoder.set_profile_clock(clock);
    }
    /// Returns and clears the AC-3 decode-phase timings.
    #[cfg(feature = "ac3-profile")]
    pub fn take_profile(&mut self) -> dvd_p4_ac3::DecodeProfile {
        self.decoder.take_profile()
    }
    /// Returns and clears time spent converting decoded AC-3 samples to PCM.
    #[cfg(feature = "ac3-profile")]
    pub fn take_convert_profile(&mut self) -> (u64, u64) {
        let result = (self.convert_micros, self.convert_frames);
        self.convert_micros = 0;
        self.convert_frames = 0;
        result
    }
    /// Uses platform-owned AC-3 sample buffers. The native buffer holds 9216
    /// samples. The PCM buffer holds 1536 frames at the output channel count.
    /// # Errors
    /// Rejects unsupported channel counts or undersized buffers.
    pub fn with_storage(
        channels: u8,
        output_channels: u8,
        work: W,
        mut native: N,
        mut pcm: P,
    ) -> io::Result<Self> {
        if !(1..=6).contains(&channels) || !matches!(output_channels, 2 | 6) {
            return Err(invalid("audio channels"));
        }
        if native.as_mut().len() != 9216
            || pcm.as_mut().len() != 1536 * usize::from(output_channels) * 2
        {
            return Err(invalid("AC-3 buffer length"));
        }
        Ok(Self {
            decoder: allocate_decoder(),
            work,
            native,
            pcm,
            output_channels,
            encoded: [0; 3840],
            filled: 0,
            required: 6,
            synced: false,
            anchor: None,
            sample: 0,
            clock_sample: 0,
            clock_segment: false,
            trim_frames: 0,
            channels,
            #[cfg(feature = "ac3-profile")]
            convert_micros: 0,
            #[cfg(feature = "ac3-profile")]
            convert_frames: 0,
        })
    }
    /// Number of encoded bytes retained at a cut or incomplete final frame.
    #[must_use]
    pub const fn pending_bytes(&self) -> usize {
        self.filled
    }

    /// Marks a declared DVD clock reset without flushing decoded audio.
    /// The next timestamp can overlap by less than one AC-3 frame. Remove
    /// that prefix from PCM; keep all other discontinuities as errors.
    pub fn begin_clock_segment(&mut self) {
        self.clock_segment = true;
    }

    fn timestamp(&mut self, pts: Option<u64>) -> io::Result<u64> {
        const MODULUS: u64 = 1 << 33;
        if pts.is_some_and(|raw| raw >= MODULUS) {
            return Err(invalid("PTS exceeds 33 bits"));
        }
        let elapsed = self
            .clock_sample
            .checked_mul(15)
            .ok_or_else(|| invalid("audio time overflow"))?;
        let base = if let Some(base) = self.anchor {
            base
        } else {
            let base = pts.ok_or_else(|| invalid("AC-3 has no initial PTS"))? * 8;
            self.anchor = Some(base);
            base
        };
        let expected = base
            .checked_add(elapsed)
            .ok_or_else(|| invalid("audio time overflow"))?;
        if let Some(raw) = pts {
            let delta = raw.wrapping_sub((expected / 8) % MODULUS) & (MODULUS - 1);
            let segment = core::mem::take(&mut self.clock_segment);
            if delta > 1 && delta < MODULUS - 1 {
                let overlap = MODULUS - delta;
                if !segment || overlap >= 2880 {
                    return Err(invalid("AC-3 timestamp discontinuity"));
                }
                // Round upward to the first sample not already delivered.
                self.trim_frames = usize::try_from((overlap * 8).div_ceil(15))
                    .map_err(|_| invalid("AC-3 overlap overflow"))?;
                let start = expected - overlap * 8;
                self.anchor = Some(start);
                self.clock_sample = 0;
                return Ok(start);
            }
        }
        Ok(expected)
    }
    /// Routes complete bounded DVD AC-3 units to PCM.
    /// # Errors
    /// Rejects malformed packets, codec errors, or a failed output callback.
    #[allow(clippy::too_many_lines)]
    pub fn push(
        &mut self,
        payload: &[u8],
        pts: Option<u64>,
        emit: &mut impl FnMut(AudioOutput, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if payload.len() < 4 {
            return Err(invalid("truncated AC-3 DVD header"));
        }
        let count = usize::from(payload[1]);
        let pointer = usize::from(u16::from_be_bytes([payload[2], payload[3]]));
        let data = &payload[4..];
        let first = if count == 0 {
            if pts.is_some() {
                return Err(invalid("AC-3 PTS without frame start"));
            }
            None
        } else {
            if pointer == 0 || pointer > data.len() {
                return Err(invalid("AC-3 first-access-unit pointer"));
            }
            Some(pointer - 1)
        };
        let mut cursor = 0;
        if !self.synced {
            let Some(offset) = first else {
                return Ok(());
            };
            cursor = offset;
            self.synced = true;
        }
        let mut starts = 0;
        while cursor < data.len() {
            if self.filled == 0 {
                if starts == 0 && first != Some(cursor) {
                    return Err(invalid("AC-3 pointer disagrees with frame boundary"));
                }
                self.timestamp(if starts == 0 { pts } else { None })?;
                starts += 1;
                self.required = 6;
            }
            let copy = (self.required - self.filled).min(data.len() - cursor);
            self.encoded[self.filled..self.filled + copy]
                .copy_from_slice(&data[cursor..cursor + copy]);
            self.filled += copy;
            cursor += copy;
            if self.filled < self.required {
                break;
            }
            if self.required == 6 {
                let header = FrameHeader::parse(&self.encoded[..6]).map_err(invalid)?;
                if header.sample_rate_hz != 48_000 || header.bit_rate_bps > 448_000 {
                    return Err(invalid("AC-3 outside DVD rate limits"));
                }
                self.required = header.frame_len;
                // A PES can end exactly after the six-byte prefix.
                if self.filled < self.required {
                    continue;
                }
            }
            let info = self
                .decoder
                .decode_frame(
                    &self.encoded[..self.required],
                    self.native.as_mut(),
                    &mut self.work,
                )
                .map_err(invalid)?;
            if info.format.channels() != usize::from(self.channels) {
                return Err(invalid("AC-3 channel count differs from IFO"));
            }
            let convert = if self.output_channels == 6 {
                surround
            } else {
                #[cfg(feature = "f32-downmix")]
                {
                    downmix_f32
                }
                #[cfg(not(feature = "f32-downmix"))]
                {
                    downmix
                }
            };
            #[cfg(feature = "ac3-profile")]
            let convert_started = Instant::now();
            convert(
                info.format,
                info.mix,
                &self.native.as_mut()[..info.samples_written],
                self.pcm.as_mut(),
            );
            #[cfg(feature = "ac3-profile")]
            {
                self.convert_micros = self.convert_micros.saturating_add(
                    u64::try_from(convert_started.elapsed().as_micros()).unwrap_or(u64::MAX),
                );
                self.convert_frames = self.convert_frames.saturating_add(1);
            }
            let trim = core::mem::take(&mut self.trim_frames);
            let frames = 1536 - trim;
            let output = AudioOutput {
                first_sample: self.sample,
                sample_frames: frames,
                first_tick_720khz: self.timestamp(None)? + trim as u64 * 15,
            };
            if frames != 0 {
                let byte_offset = trim * usize::from(self.output_channels) * 2;
                emit(output, &self.pcm.as_mut()[byte_offset..])?;
            }
            self.sample = self
                .sample
                .checked_add(frames as u64)
                .ok_or_else(|| invalid("audio sample overflow"))?;
            self.clock_sample = self
                .clock_sample
                .checked_add(1536)
                .ok_or_else(|| invalid("audio sample overflow"))?;
            self.filled = 0;
        }
        if starts != count {
            return Err(invalid("AC-3 frame count disagrees with packet"));
        }
        Ok(())
    }
}

/// Route AC-3 Table 4.3 channel order into FL, FR, FC, LFE, SL, SR.
/// Dialogue gain applies to every source channel, including LFE. No downmix
/// headroom or bass-management gain is applied to native surround output.
fn surround(format: AudioFormat, mix: MixMetadata, native: &[f32], output: &mut [u8]) {
    let gain = mix
        .dialogue_normalization
        .map(|level| 10_f64.powf((f64::from(level) - 31.0) / 20.0));
    for (index, frame) in native.chunks_exact(format.channels()).enumerate() {
        let mut speakers = [0_f64; 6];
        let mut take = |to: usize, from: usize| {
            speakers[to] = f64::from(frame[from]) * gain[0];
        };
        match format.audio_coding_mode {
            1 => take(2, 0),
            3 | 5 | 7 => {
                take(0, 0);
                take(2, 1);
                take(1, 2);
            }
            _ => {
                take(0, 0);
                take(1, 1);
            }
        }
        match format.audio_coding_mode {
            4 | 5 => {
                let mono = f64::from(frame[format.full_bandwidth_channels() - 1])
                    * gain[0]
                    * core::f64::consts::FRAC_1_SQRT_2;
                speakers[4] = mono;
                speakers[5] = mono;
            }
            6 | 7 => {
                speakers[4] = f64::from(frame[format.full_bandwidth_channels() - 2]) * gain[0];
                speakers[5] = f64::from(frame[format.full_bandwidth_channels() - 1]) * gain[0];
            }
            _ => (),
        }
        if format.audio_coding_mode == 0 {
            speakers[1] = f64::from(frame[1]) * gain[1];
        }
        if format.lfe {
            speakers[3] = f64::from(frame[format.full_bandwidth_channels()]) * gain[0];
        }
        for (speaker, sample) in speakers.into_iter().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            let pcm = (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            let at = index * 12 + speaker * 2;
            output[at..at + 2].copy_from_slice(&pcm.to_le_bytes());
        }
    }
}

/// Lo/Ro with legacy BSI levels, dialogue normalization, and constant headroom.
/// ETSI TS 102 366 V1.4.1, 4.4.2.4/5/8, 6.6 and 6.8.1. LFE is omitted.
fn downmix_weights(format: AudioFormat, mix: MixMetadata) -> [[f64; 6]; 2] {
    let mut weights = [[0.0_f64; 6]; 2];
    let center = match mix.center_level {
        0 => core::f64::consts::FRAC_1_SQRT_2,
        2 => 0.5,
        _ => 10_f64.powf(-4.5 / 20.0),
    };
    let surround = match mix.surround_level {
        0 => core::f64::consts::FRAC_1_SQRT_2,
        2 => 0.0,
        _ => 0.5,
    };
    match format.audio_coding_mode {
        1 => {
            weights[0][0] = core::f64::consts::FRAC_1_SQRT_2;
            weights[1][0] = weights[0][0];
        }
        3 | 5 | 7 => {
            weights[0][0] = 1.0;
            weights[1][2] = 1.0;
            weights[0][1] = center;
            weights[1][1] = center;
        }
        _ => {
            weights[0][0] = 1.0;
            weights[1][1] = 1.0;
        }
    }
    match format.audio_coding_mode {
        4 | 5 => {
            let index = format.full_bandwidth_channels() - 1;
            weights[0][index] = surround * core::f64::consts::FRAC_1_SQRT_2;
            weights[1][index] = weights[0][index];
        }
        6 | 7 => {
            let index = format.full_bandwidth_channels() - 2;
            weights[0][index] = surround;
            weights[1][index + 1] = surround;
        }
        _ => (),
    }
    let headroom = weights[0]
        .iter()
        .sum::<f64>()
        .max(weights[1].iter().sum::<f64>())
        .max(1.0);
    for (side, row) in weights.iter_mut().enumerate() {
        let programme = if format.audio_coding_mode == 0 {
            side
        } else {
            0
        };
        let gain = 10_f64.powf((f64::from(mix.dialogue_normalization[programme]) - 31.0) / 20.0)
            / headroom;
        for weight in row {
            *weight *= gain;
        }
    }
    weights
}

#[cfg(any(not(feature = "f32-downmix"), test))]
fn downmix(format: AudioFormat, mix: MixMetadata, native: &[f32], output: &mut [u8]) {
    let weights = downmix_weights(format, mix);
    for (index, frame) in native.chunks_exact(format.channels()).enumerate() {
        for (side, row) in weights.iter().enumerate() {
            let sample: f64 = frame
                .iter()
                .zip(row)
                .map(|(&x, &weight)| f64::from(x) * weight)
                .sum();
            // Saturating, rounded conversion to the player's S16LE format.
            #[allow(clippy::cast_possible_truncation)]
            let quantized = (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            output[index * 4 + side * 2..index * 4 + side * 2 + 2]
                .copy_from_slice(&quantized.to_le_bytes());
        }
    }
}

#[cfg(any(feature = "f32-downmix", test))]
#[allow(clippy::cast_possible_truncation)]
fn downmix_f32(format: AudioFormat, mix: MixMetadata, native: &[f32], output: &mut [u8]) {
    let weights = downmix_weights(format, mix).map(|row| row.map(|weight| weight as f32));
    for (index, frame) in native.chunks_exact(format.channels()).enumerate() {
        for (side, row) in weights.iter().enumerate() {
            let sample: f32 = frame.iter().zip(row).map(|(&x, &weight)| x * weight).sum();
            let quantized = (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            output[index * 4 + side * 2..index * 4 + side * 2 + 2]
                .copy_from_slice(&quantized.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Ac3Packets, Audio, AudioOutput, DtsPacketStream, downmix, downmix_f32, dts_mix,
        dts_primary_count, surround,
    };
    use dvd_p4_ac3::{AudioFormat, MixMetadata};
    use dvd_p4_dts::{DvdFrameAssembler, MAX_FRAME_LEN};
    use dvd_p4_dvd_ifo::{AudioCodec, AudioStream};
    use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};

    const MONO: &[u8] = include_bytes!("../../../testdata/ac3/mono48.ac3");

    #[test]
    #[allow(clippy::float_cmp)] // Unity gain is exact; split gains use a tolerance.
    fn dts_mix_gains_and_invalid_arrangements() {
        assert_eq!(dts_mix(0, &[1.0]).unwrap().center, 1.0);
        // A unit rear-center input splits equally at -3 dB into both surrounds.
        let mix = dts_mix(12, &[0.0, 1.0, 0.0, 0.0, 0.0, 0.0]).unwrap();
        let two: super::DtsSample = 2.0;
        let expected = 1.0 / two.sqrt();
        assert!((mix.surround_left - expected).abs() < 1e-6);
        assert!((mix.surround_right - expected).abs() < 1e-6);
        assert!(dts_mix(9, &[0.0; 4]).is_err());
        assert_eq!(dts_primary_count(16), None);
    }

    #[test]
    fn generated_dts_vob_produces_clocked_stereo_pcm() {
        let bytes = include_bytes!("../../../testdata/dts/stereo48.vob");
        let mut scratch = vec![0; MAX_UNIT_BYTES];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        let mut audio = Audio::with_channels(
            AudioStream {
                codec: AudioCodec::Dts,
                stream_number: 0,
                channels: 2,
                lpcm: None,
            },
            2,
        )
        .unwrap();
        let mut offset = 0;
        let mut frames = 0;
        let mut first_tick = None;
        let mut peak = 0_i16;
        while offset < bytes.len() {
            let progress = parser.push(&bytes[offset..]);
            assert!(progress.consumed > 0);
            offset += progress.consumed;
            match progress.status {
                Status::NeedInput
                | Status::Event(
                    Event::Pack { .. }
                    | Event::Skipped { .. }
                    | Event::Video { .. }
                    | Event::Audio { .. }
                    | Event::End,
                ) => {}
                Status::Event(Event::PrivateStream1 {
                    payload, pts_90khz, ..
                }) => {
                    audio
                        .push(payload, pts_90khz, |info, pcm| {
                            assert_eq!(info.first_sample, frames);
                            assert_eq!(info.sample_frames, 512);
                            assert_eq!(pcm.len(), 512 * 4);
                            first_tick.get_or_insert(info.first_tick_720khz);
                            assert_eq!(info.first_tick_720khz, first_tick.unwrap() + frames * 15);
                            for bytes in pcm.as_chunks::<2>().0 {
                                peak = peak.max(i16::from_le_bytes([bytes[0], bytes[1]]).abs());
                            }
                            frames += 512;
                            Ok(())
                        })
                        .unwrap();
                }
                Status::Error(error) => panic!("VOB parse at {offset}: {error:?}"),
            }
        }
        parser.finish().unwrap();
        assert_eq!(audio.finish(false).unwrap(), 0);
        assert_eq!(frames, 24 * 512);
        assert!(peak > 1000);
    }

    #[test]
    fn dts_packet_clock_uses_caller_storage_and_resets_on_seek() {
        let frame = &include_bytes!("../../../testdata/dts/surround51.dts")[..2048];
        let mut packet = Vec::with_capacity(4 + frame.len());
        packet.extend_from_slice(&[0x88, 1, 0, 1]);
        packet.extend_from_slice(frame);
        let assembler = DvdFrameAssembler::with_storage(0, vec![0; MAX_FRAME_LEN]).unwrap();
        let mut stream = DtsPacketStream::with_assembler(assembler);
        for (pts, first_sample) in [(90_000, 0), (90_960, 512)] {
            stream
                .push_packet(&packet, Some(pts), |frame, start| {
                    assert_eq!(frame.bytes.len(), 2048);
                    assert_eq!(start.first_sample, first_sample);
                    assert_eq!(start.first_tick_720khz, 720_000 + first_sample * 15);
                    Ok(512)
                })
                .unwrap();
        }
        stream.finish().unwrap();
        stream.reset();
        stream
            .push_packet(&packet, Some(180_000), |_, start| {
                assert_eq!(start.first_sample, 0);
                assert_eq!(start.first_tick_720khz, 1_440_000);
                Ok(512)
            })
            .unwrap();
    }

    #[test]
    fn generated_dts_surround_routes_center_and_lfe_clock() {
        let stream = include_bytes!("../../../testdata/dts/surround51.dts");
        let mut audio = Audio::with_channels(
            AudioStream {
                codec: AudioCodec::Dts,
                stream_number: 0,
                channels: 6,
                lpcm: None,
            },
            6,
        )
        .unwrap();
        let mut offset = 0;
        let mut samples = 0;
        let mut center_peak = 0_i16;
        while offset < stream.len() {
            let frame = &stream[offset..offset + 2048];
            let mut packet = Vec::with_capacity(4 + frame.len());
            packet.extend_from_slice(&[0x88, 1, 0, 1]);
            packet.extend_from_slice(frame);
            let pts = 90_000 + (samples / 512) * 960;
            audio
                .push(&packet, Some(pts), |info, pcm| {
                    assert_eq!(info.first_sample, samples);
                    assert_eq!(info.sample_frames, 512);
                    assert_eq!(pcm.len(), 512 * 12);
                    for frame in pcm.as_chunks::<12>().0 {
                        center_peak =
                            center_peak.max(i16::from_le_bytes([frame[4], frame[5]]).abs());
                    }
                    samples += 512;
                    Ok(())
                })
                .unwrap();
            offset += 2048;
        }
        assert_eq!(audio.finish(false).unwrap(), 0);
        assert_eq!(samples, 24 * 512);
        assert!(center_peak > 1000);
    }
    fn audio() -> Audio {
        Audio::new(AudioStream {
            codec: AudioCodec::Ac3,
            stream_number: 2,
            channels: 1,
            lpcm: None,
        })
        .unwrap()
    }
    // The independent source fixture has four 768-byte frames. No production
    // header parser or packet builder is used to derive these packet headers.
    fn packet(start: usize, end: usize) -> (Vec<u8>, Option<u64>) {
        let starts: Vec<_> = (0..4)
            .map(|n| n * 768)
            .filter(|&at| at >= start && at < end)
            .collect();
        let pointer = starts.first().map_or(0, |&at| at - start + 1);
        let mut data = vec![0x82, u8::try_from(starts.len()).unwrap()];
        data.extend(u16::try_from(pointer).unwrap().to_be_bytes());
        data.extend_from_slice(&MONO[start..end]);
        (
            data,
            starts
                .first()
                .map(|&at| 90_000 + u64::try_from(at / 768).unwrap() * 2880),
        )
    }
    #[test]
    fn ac3_clock_segment_trims_overlap_without_changing_output_sample_order() {
        for origin in [0, 90_000, (1_u64 << 33) - 1000] {
            let mut decoder = Ac3Packets::new(1, 2).unwrap();
            let mut baseline = Ac3Packets::new(1, 2).unwrap();
            let mut expected = Vec::new();
            let mut actual = Vec::new();
            let mut times = Vec::new();
            for frame in 0..4 {
                let (payload, _) = packet(frame * 768, (frame + 1) * 768);
                let native = origin + frame as u64 * 2880;
                baseline
                    .push(&payload, Some(native & ((1 << 33) - 1)), &mut |_, pcm| {
                        expected.extend_from_slice(if frame == 1 { &pcm[1208 * 4..] } else { pcm });
                        Ok(())
                    })
                    .unwrap();
                if frame == 1 {
                    decoder.begin_clock_segment();
                }
                let pts = (native - if frame > 0 { 2265 } else { 0 }) & ((1 << 33) - 1);
                decoder
                    .push(&payload, Some(pts), &mut |metadata, pcm| {
                        times.push((
                            metadata.first_sample,
                            metadata.sample_frames,
                            metadata.first_tick_720khz,
                        ));
                        actual.extend_from_slice(pcm);
                        Ok(())
                    })
                    .unwrap();
            }
            assert_eq!(
                actual, expected,
                "trim PCM without changing decoder history"
            );
            assert_eq!(
                times,
                [
                    (0, 1536, origin * 8),
                    (1536, 328, origin * 8 + 23040),
                    (1864, 1536, origin * 8 + 27960),
                    (3400, 1536, origin * 8 + 51000),
                ]
            );
            assert_eq!(decoder.pending_bytes(), 0);
        }
    }

    #[test]
    fn ac3_clock_segment_preserves_split_frames_and_rejects_other_discontinuities() {
        let mut decoder = Ac3Packets::new(1, 2).unwrap();
        let mut times = Vec::new();
        for (start, end) in [(0, 900), (900, 1536), (1536, 2304)] {
            let (payload, pts) = packet(start, end);
            decoder
                .push(&payload, pts, &mut |m, _| {
                    times.push((m.first_sample, m.first_tick_720khz));
                    Ok(())
                })
                .unwrap();
            if start == 0 {
                decoder.begin_clock_segment();
            }
        }
        assert_eq!(times, [(0, 720_000), (1536, 743_040), (3072, 766_080)]);
        let (payload, _) = packet(2304, 3072);
        // The valid boundary timestamp consumed the permission. A later bad PTS fails.
        assert!(
            decoder
                .push(&payload, Some(98640 - 2265), &mut |_, _| Ok(()))
                .is_err()
        );
        for (marked, delta) in [(false, -2265_i64), (true, 90), (true, -2880)] {
            let mut decoder = Ac3Packets::new(1, 2).unwrap();
            let (first, pts) = packet(0, 768);
            decoder.push(&first, pts, &mut |_, _| Ok(())).unwrap();
            if marked {
                decoder.begin_clock_segment();
            }
            let (next, _) = packet(768, 1536);
            assert!(
                decoder
                    .push(
                        &next,
                        Some(u64::try_from(92_880_i64 + delta).unwrap()),
                        &mut |_, _| Ok(())
                    )
                    .is_err()
            );
        }
    }

    #[test]
    fn packet_splits_preserve_pcm_and_frame_pts() {
        let mut baseline = None;
        for chunk in [1, 2, 3, 5, 6, 7, 127, 767, 768, 769, 1537, 4096] {
            let mut decoder = audio();
            let mut samples = Vec::new();
            let mut times = Vec::new();
            for start in (0..MONO.len()).step_by(chunk) {
                let (payload, pts) = packet(start, (start + chunk).min(MONO.len()));
                decoder
                    .push(&payload, pts, |metadata, pcm| {
                        times.push((metadata.first_sample, metadata.first_tick_720khz));
                        samples.extend_from_slice(pcm);
                        Ok(())
                    })
                    .unwrap();
            }
            assert_eq!(
                times,
                [
                    (0, 720_000),
                    (1536, 743_040),
                    (3072, 766_080),
                    (4608, 789_120)
                ]
            );
            assert_eq!(decoder.finish(false).unwrap(), 0);
            assert_eq!(samples.len(), 4 * 1536 * 4);
            if let Some(expected) = &baseline {
                assert_eq!(&samples, expected);
            } else {
                baseline = Some(samples);
            }
        }
    }
    #[test]
    fn skips_initial_continuation_and_unselected_tracks() {
        let mut decoder = audio();
        decoder
            .push(&[0x80], Some(0), |_, _| panic!("unselected stream"))
            .unwrap();
        let (payload, pts) = packet(123, 1800);
        let mut frames = Vec::new();
        decoder
            .push(&payload, pts, |output, _| {
                frames.push(output);
                Ok(())
            })
            .unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].first_sample, 0);
        assert_eq!(frames[0].first_tick_720khz, 743_040);
        assert!(decoder.finish(false).is_err());
        assert_eq!(decoder.finish(true).unwrap(), 264);
    }
    #[test]
    fn validates_counts_pointers_pts_and_selected_format() {
        let (valid, pts) = packet(0, 768);
        let mut corrupt = valid.clone();
        corrupt[100] ^= 1;
        assert!(
            audio()
                .push(&corrupt, pts, |_, _| panic!("corrupt frame was delivered"))
                .is_err()
        );
        for index in [1, 2, 3] {
            let mut bad = valid.clone();
            bad[index] ^= 1;
            assert!(audio().push(&bad, pts, |_, _| Ok(())).is_err());
        }
        assert!(audio().push(&valid, None, |_, _| Ok(())).is_err());
        assert!(audio().push(&valid, Some(1 << 33), |_, _| Ok(())).is_err());
        let mut decoder = audio();
        decoder.push(&valid, pts, |_, _| Ok(())).unwrap();
        assert!(decoder.push(&valid, Some(90_001), |_, _| Ok(())).is_err());
        let mut mismatch = Audio::new(AudioStream {
            codec: AudioCodec::Ac3,
            stream_number: 2,
            channels: 2,
            lpcm: None,
        })
        .unwrap();
        assert!(
            mismatch
                .push(&valid, pts, |_, _| panic!("wrong IFO format"))
                .is_err()
        );
        let mut no_start = vec![0x82, 0, 0, 0];
        no_start.extend_from_slice(&MONO[..100]);
        assert!(audio().push(&no_start, pts, |_, _| Ok(())).is_err());
    }
    #[test]
    fn pts_wrap_is_extended_on_the_sample_clock() {
        let (packet, _) = packet(0, 768);
        let start = (1_u64 << 33) - 2880;
        let mut decoder = audio();
        let mut times = Vec::<AudioOutput>::new();
        decoder
            .push(&packet, Some(start), |out, _| {
                times.push(out);
                Ok(())
            })
            .unwrap();
        decoder
            .push(&packet, Some(0), |out, _| {
                times.push(out);
                Ok(())
            })
            .unwrap();
        assert_eq!(times[1].first_tick_720khz, 1_u64 << 36);
        assert_eq!(times[1].first_sample, 1536);
    }
    #[test]
    fn downmix_keeps_center_and_surround_and_omits_lfe() {
        let format = AudioFormat {
            sample_rate_hz: 48_000,
            audio_coding_mode: 7,
            lfe: true,
        };
        let mix = MixMetadata {
            center_level: 2,
            surround_level: 1,
            dialogue_normalization: [31; 2],
        };
        for (channel, expected) in [
            (0, [16384, 0]),
            (1, [8192, 8192]),
            (2, [0, 16384]),
            (3, [8192, 0]),
            (4, [0, 8192]),
            (5, [0, 0]),
        ] {
            let mut native = [0.0; 6];
            native[channel] = 1.0;
            let mut output = [0; 4];
            downmix(format, mix, &native, &mut output);
            assert_eq!(
                [
                    i16::from_le_bytes([output[0], output[1]]),
                    i16::from_le_bytes([output[2], output[3]])
                ],
                expected
            );
        }
    }

    #[test]
    fn single_precision_downmix_tracks_scalar_for_every_channel_mode() {
        for mode in 0..=7 {
            for lfe in [false, true] {
                let format = AudioFormat {
                    sample_rate_hz: 48_000,
                    audio_coding_mode: mode,
                    lfe,
                };
                let mut native = Vec::with_capacity(128 * format.channels());
                let mut state = 0x1234_5678_u32;
                for _ in 0..128 * format.channels() {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let value = u16::try_from(state >> 16).unwrap();
                    native.push((f32::from(value) / f32::from(u16::MAX)) * 2.2 - 1.1);
                }
                for center_level in 0..=2 {
                    for surround_level in 0..=2 {
                        let mix = MixMetadata {
                            center_level,
                            surround_level,
                            dialogue_normalization: [20, 31],
                        };
                        let mut scalar = vec![0; 128 * 4];
                        let mut fast = vec![0; 128 * 4];
                        downmix(format, mix, &native, &mut scalar);
                        downmix_f32(format, mix, &native, &mut fast);
                        for (reference, actual) in scalar
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .zip(fast.as_chunks::<2>().0)
                        {
                            let reference = i16::from_le_bytes(*reference);
                            let actual = i16::from_le_bytes(*actual);
                            assert!(
                                (i32::from(reference) - i32::from(actual)).abs() <= 2,
                                "mode={mode} lfe={lfe} center={center_level} surround={surround_level} reference={reference} actual={actual}"
                            );
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn lpcm_fills_only_front_channels_in_surround_output() {
        let mut audio = Audio::with_channels(
            AudioStream {
                codec: AudioCodec::Lpcm,
                stream_number: 0,
                channels: 2,
                lpcm: None,
            },
            6,
        )
        .unwrap();
        let mut payload = vec![0xa0, 1, 0, 4, 0, 1, 0x80];
        payload.extend([0x12, 0x34, 0xfe, 0xdc].repeat(80));
        let mut count = 0;
        audio
            .push(&payload, Some(90_000), |info, samples| {
                assert_eq!(samples.len(), info.sample_frames * 12);
                for frame in samples.as_chunks::<12>().0 {
                    assert_eq!(frame, &[0x34, 0x12, 0xdc, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0]);
                }
                count += info.sample_frames;
                Ok(())
            })
            .unwrap();
        assert_eq!(count, 80);
    }

    #[test]
    fn native_surround_preserves_each_speaker_and_lfe_without_downmix_gain() {
        let format = AudioFormat {
            sample_rate_hz: 48_000,
            audio_coding_mode: 7,
            lfe: true,
        };
        let mix = MixMetadata {
            center_level: 0,
            surround_level: 0,
            dialogue_normalization: [31; 2],
        };
        // Independent one-channel impulses: AC-3 order is L,C,R,Ls,Rs,LFE.
        for (source, target) in [(0, 0), (1, 2), (2, 1), (3, 4), (4, 5), (5, 3)] {
            let mut native = [0.; 6];
            native[source] = 0.5;
            let mut pcm = [0; 12];
            surround(format, mix, &native, &mut pcm);
            let values: Vec<_> = pcm
                .as_chunks::<2>()
                .0
                .iter()
                .map(|bytes| i16::from_le_bytes(*bytes))
                .collect();
            for (speaker, value) in values.into_iter().enumerate() {
                assert_eq!(value, if speaker == target { 16384 } else { 0 });
            }
        }
        let mut pcm = [0; 12];
        surround(
            format,
            MixMetadata {
                dialogue_normalization: [11; 2],
                ..mix
            },
            &[1., 0., 0., 0., 0., 1.],
            &mut pcm,
        );
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 3277);
        assert_eq!(i16::from_le_bytes([pcm[6], pcm[7]]), 3277);
    }

    #[test]
    fn mono_stereo_and_single_surround_have_explicit_routes() {
        let mix = MixMetadata {
            center_level: 0,
            surround_level: 0,
            dialogue_normalization: [31; 2],
        };
        for (mode, input, expected) in [
            (1, vec![0.5], [0, 0, 16384, 0, 0, 0]),
            (2, vec![0.5, -0.5], [16384, -16384, 0, 0, 0, 0]),
            (4, vec![0., 0., 0.5], [0, 0, 0, 0, 11585, 11585]),
        ] {
            let mut pcm = [0; 12];
            surround(
                AudioFormat {
                    sample_rate_hz: 48_000,
                    audio_coding_mode: mode,
                    lfe: false,
                },
                mix,
                &input,
                &mut pcm,
            );
            assert_eq!(
                pcm.as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(i16::from_le_bytes)
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn dialogue_gain_and_stereo_saturation_are_defined() {
        let format = AudioFormat {
            sample_rate_hz: 48_000,
            audio_coding_mode: 2,
            lfe: false,
        };
        let mut mix = MixMetadata {
            center_level: 0,
            surround_level: 0,
            dialogue_normalization: [31; 2],
        };
        let mut output = [0; 4];
        downmix(format, mix, &[1.0, -1.0], &mut output);
        assert_eq!(output, [255, 127, 0, 128]);
        mix.dialogue_normalization = [11; 2];
        downmix(format, mix, &[1.0, -1.0], &mut output);
        assert_eq!(i16::from_le_bytes([output[0], output[1]]), 3277);
        assert_eq!(i16::from_le_bytes([output[2], output[3]]), -3277);
    }

    #[test]
    fn selected_mp2_pes_produces_clocked_stereo_pcm() {
        let input = include_bytes!("../../../testdata/mp2/stereo48.mp2");
        let frame_len = dvd_p4_mp2::FrameHeader::parse(input).unwrap().frame_len;
        let mut audio = Audio::with_channels(
            AudioStream {
                codec: AudioCodec::Mp2,
                stream_number: 3,
                channels: 2,
                lpcm: None,
            },
            2,
        )
        .unwrap();
        let mut output = Vec::new();
        audio
            .push_mpeg(0xc2, &input[..frame_len], Some(90_000), |_, _| {
                panic!("unselected MP2 stream was decoded")
            })
            .unwrap();
        audio
            .push_mpeg(0xc3, &input[..11], Some(90_000), |_, _| {
                panic!("incomplete MP2 frame was emitted")
            })
            .unwrap();
        audio
            .push_mpeg(0xc3, &input[11..frame_len * 2], None, |start, samples| {
                output.push((start, samples.to_vec()));
                Ok(())
            })
            .unwrap();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].0.first_sample, 0);
        assert_eq!(output[0].0.first_tick_720khz, 720_000);
        assert_eq!(output[1].0.first_sample, 1152);
        assert_eq!(output[1].0.first_tick_720khz, 737_280);
        assert!(output.iter().all(|(_, pcm)| pcm.len() == 1152 * 4));
        assert_eq!(audio.finish(false).unwrap(), 0);

        let mut surround = Audio::with_channels(
            AudioStream {
                codec: AudioCodec::Mp2,
                stream_number: 3,
                channels: 2,
                lpcm: None,
            },
            6,
        )
        .unwrap();
        surround
            .push_mpeg(0xc3, &input[..frame_len], Some(90_000), |_, pcm| {
                for sample in pcm.as_chunks::<12>().0 {
                    assert_eq!(&sample[4..], &[0; 8]);
                }
                Ok(())
            })
            .unwrap();
    }
}
