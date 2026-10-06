use crate::{
    ChannelMode, Error, Frame, FrameHeader, MAX_CHANNELS, SAMPLES_PER_FRAME,
    allocation::Allocation, bits::Bits, numeric::SCALE, synthesis::synthesize,
};

/// Audio decode failures. Output and persistent state remain unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    Frame(Error),
    OutputTooSmall { required: usize, available: usize },
    FormatChanged,
    CrcMismatch { expected: u16, actual: u16 },
    InvalidSyntax { bit: usize, field: &'static str },
}

/// Metadata for one decoded frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedFrame {
    pub header: FrameHeader,
    pub bytes_consumed: usize,
    /// Total interleaved PCM values, not sample frames.
    pub samples_written: usize,
}

/// Persistent synthesis history. The caller selects its storage location.
pub struct Decoder {
    history: [[f32; 1024]; MAX_CHANNELS],
    #[cfg(feature = "ring-history")]
    history_head: [usize; MAX_CHANNELS],
    format: Option<(u32, usize)>,
    #[cfg(feature = "profile")]
    profile_clock: Option<fn() -> u32>,
    #[cfg(feature = "profile")]
    profile: DecodeProfile,
}

/// Cycle counts for MPEG-1 Layer II decoder stages.
#[cfg(feature = "profile")]
#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeProfile {
    pub unpack: u64,
    pub history: u64,
    pub matrix: u64,
    pub window: u64,
    pub frames: u64,
}

#[cfg(feature = "profile")]
pub(crate) fn record_phase(clock: Option<fn() -> u32>, started: Option<u32>, total: &mut u64) {
    if let (Some(clock), Some(started)) = (clock, started) {
        *total = total.saturating_add(u64::from(clock().wrapping_sub(started)));
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            history: [[0.0; 1024]; MAX_CHANNELS],
            #[cfg(feature = "ring-history")]
            history_head: [0; MAX_CHANNELS],
            format: None,
            #[cfg(feature = "profile")]
            profile_clock: None,
            #[cfg(feature = "profile")]
            profile: DecodeProfile {
                unpack: 0,
                history: 0,
                matrix: 0,
                window: 0,
                frames: 0,
            },
        }
    }

    /// Set a cycle clock for diagnostic stage timing.
    #[cfg(feature = "profile")]
    pub fn set_profile_clock(&mut self, clock: fn() -> u32) {
        self.profile_clock = Some(clock);
    }

    /// Return and clear the diagnostic cycle counts.
    #[cfg(feature = "profile")]
    pub fn take_profile(&mut self) -> DecodeProfile {
        core::mem::take(&mut self.profile)
    }

    /// Clear the filter history after a seek or format change.
    pub fn reset(&mut self) {
        self.history.fill([0.0; 1024]);
        #[cfg(feature = "ring-history")]
        self.history_head.fill(0);
        self.format = None;
        #[cfg(feature = "profile")]
        {
            self.profile = DecodeProfile::default();
        }
    }

    /// Validate and decode the first complete frame into interleaved PCM.
    ///
    /// Scratch contents are unspecified on error. The output slice and this
    /// decoder remain unchanged. Extra input and output capacity are untouched.
    ///
    /// # Errors
    /// Returns errors for invalid frames, CRC, audio syntax, short output,
    /// or a sample-rate/channel-count change without a reset.
    pub fn decode_frame(
        &mut self,
        input: &[u8],
        output: &mut [f32],
        work: &mut Workspace,
    ) -> Result<DecodedFrame, DecodeError> {
        let (frame, _) = Frame::parse(input).map_err(DecodeError::Frame)?;
        let header = frame.header;
        let channels = header.mode.channels();
        let format = (header.sample_rate_hz, channels);
        if self.format.is_some_and(|old| old != format) {
            return Err(DecodeError::FormatChanged);
        }
        let required = SAMPLES_PER_FRAME * channels;
        if output.len() < required {
            return Err(DecodeError::OutputTooSmall {
                required,
                available: output.len(),
            });
        }
        #[cfg(feature = "profile")]
        let clock = self.profile_clock;
        #[cfg(feature = "profile")]
        let started = clock.map(|clock| clock());
        unpack(frame, work)?;
        #[cfg(feature = "profile")]
        record_phase(clock, started, &mut self.profile.unpack);
        // All fallible work is complete. Commit synthesis and output together.
        for (slot, bands) in work.subbands.iter().enumerate() {
            for (channel, input) in bands.iter().enumerate().take(channels) {
                let mut pcm = [0.0; 32];
                synthesize(
                    input,
                    &mut self.history[channel],
                    &mut pcm,
                    #[cfg(feature = "ring-history")]
                    &mut self.history_head[channel],
                    #[cfg(feature = "profile")]
                    clock,
                    #[cfg(feature = "profile")]
                    &mut self.profile,
                );
                for (sample, value) in pcm.into_iter().enumerate() {
                    output[(slot * 32 + sample) * channels + channel] = value;
                }
            }
        }
        self.format = Some(format);
        #[cfg(feature = "profile")]
        {
            self.profile.frames += 1;
        }
        Ok(DecodedFrame {
            header,
            bytes_consumed: header.frame_len,
            samples_written: required,
        })
    }
}

/// Caller-owned decoded subbands. No heap allocation occurs in the codec.
pub struct Workspace {
    subbands: [[[f32; 32]; MAX_CHANNELS]; 36],
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            subbands: [[[0.0; 32]; MAX_CHANNELS]; 36],
        }
    }
}

// Array dimensions follow the bitstream: subband, channel, scale-factor part.
#[allow(clippy::needless_range_loop)]
fn unpack(frame: Frame<'_>, work: &mut Workspace) -> Result<(), DecodeError> {
    let header = frame.header;
    let channels = header.mode.channels();
    let allocation = Allocation::new(header);
    let bound = if header.mode == ChannelMode::JointStereo {
        (4 * (usize::from(header.mode_extension) + 1)).min(allocation.limit)
    } else {
        allocation.limit
    };
    let mut bits = Bits::new(frame.bytes, 16);
    bits.protected(16)?;
    let expected_crc = if header.has_crc {
        // The reader returns exactly sixteen bits.
        let value = bits.read(16)?;
        Some(u16::try_from(value).expect("sixteen-bit CRC"))
    } else {
        None
    };
    let mut levels = [[0; 2]; 32];
    for band in 0..allocation.limit {
        let count = if band < bound { channels } else { 1 };
        for channel in 0..count {
            let code = bits.protected(allocation.width(band))?;
            levels[band][channel] = allocation.levels(band, code);
        }
        if band >= bound {
            levels[band][1] = levels[band][0];
        }
    }
    let mut selection = [[0; 2]; 32];
    for band in 0..allocation.limit {
        for channel in 0..channels {
            if levels[band][channel] != 0 {
                selection[band][channel] = bits.protected(2)?;
            }
        }
    }
    if let Some(expected) = expected_crc
        && bits.crc != expected
    {
        return Err(DecodeError::CrcMismatch {
            expected,
            actual: bits.crc,
        });
    }
    let mut scales = [[[0.0; 3]; 2]; 32];
    for band in 0..allocation.limit {
        for channel in 0..channels {
            if levels[band][channel] == 0 {
                continue;
            }
            let first = scale(&mut bits)?;
            scales[band][channel] = match selection[band][channel] {
                0 => [first, scale(&mut bits)?, scale(&mut bits)?],
                1 => [first, first, scale(&mut bits)?],
                2 => [first; 3],
                _ => {
                    let last = scale(&mut bits)?;
                    [first, last, last]
                }
            };
        }
    }
    work.subbands.fill([[0.0; 32]; 2]);
    for triplet in 0..12 {
        for band in 0..allocation.limit {
            let count = if band < bound { channels } else { 1 };
            for channel in 0..count {
                let samples = samples(&mut bits, levels[band][channel])?;
                for (time, sample) in samples.into_iter().enumerate() {
                    work.subbands[triplet * 3 + time][channel][band] =
                        sample * scales[band][channel][triplet / 4];
                    if band >= bound {
                        work.subbands[triplet * 3 + time][1][band] =
                            sample * scales[band][1][triplet / 4];
                    }
                }
            }
        }
    }
    Ok(())
}

fn scale(bits: &mut Bits<'_>) -> Result<f32, DecodeError> {
    let position = bits.position;
    let index = bits.read(6)? as usize;
    SCALE.get(index).copied().ok_or(DecodeError::InvalidSyntax {
        bit: position,
        field: "reserved scale factor",
    })
}

#[allow(clippy::cast_precision_loss)] // Quantizer values are at most 16 bits.
fn samples(bits: &mut Bits<'_>, levels: u32) -> Result<[f32; 3], DecodeError> {
    if levels == 0 {
        return Ok([0.0; 3]);
    }
    let mut codes = [0; 3];
    let position = bits.position;
    let width = match levels {
        3 => Some(5),
        5 => Some(7),
        9 => Some(10),
        _ => None,
    };
    if let Some(width) = width {
        let mut packed = bits.read(width)?;
        if packed >= levels * levels * levels {
            return Err(DecodeError::InvalidSyntax {
                bit: position,
                field: "grouped quantizer code",
            });
        }
        for code in &mut codes {
            *code = packed % levels;
            packed /= levels;
        }
    } else {
        let width = levels.ilog2() as usize + 1;
        for code in &mut codes {
            let position = bits.position;
            *code = bits.read(width)?;
            if *code >= levels {
                return Err(DecodeError::InvalidSyntax {
                    bit: position,
                    field: "quantizer code",
                });
            }
        }
    }
    // Algebraic reduction of sign inversion and C*(s+D), Table B.4.
    Ok(codes.map(|code| (2.0 * code as f32 - (levels - 1) as f32) / levels as f32))
}
