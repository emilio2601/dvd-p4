//! Frame decoding from ETSI TS 102 366 V1.4.1, clauses 4.3, 4.5 and 6.
use crate::{
    Frame, FrameHeader,
    allocation::{self, Channel, Parameters},
    bits::Bits,
    mantissa::{self, Groups},
    synthesis,
};

/// Samples per channel in an AC-3 frame.
pub const SAMPLES_PER_FRAME: usize = 1536;
/// Maximum native output channels, including LFE.
pub const MAX_CHANNELS: usize = 6;
const LFE: usize = 5;
const COUPLING: usize = 6;
#[cfg(feature = "f32-synthesis")]
type DelaySample = f32;
#[cfg(not(feature = "f32-synthesis"))]
type DelaySample = f64;

/// A deterministic decoding failure. Output and persistent state are unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    /// Frame boundary parsing failed.
    Header(crate::Error),
    /// A CRC residue was nonzero. Section 1 ends at the 5/8 boundary.
    CrcMismatch { section: u8 },
    /// A syntax field exceeds the frame body.
    TruncatedBits { bit: usize, needed: usize },
    /// A field or reuse request is invalid.
    InvalidSyntax { bit: usize, field: &'static str },
    /// The output cannot hold the complete interleaved frame.
    OutputTooSmall { required: usize, available: usize },
    /// Sample rate or channel layout changed. Reset before a new sequence.
    FormatChanged,
}

/// Native AC-3 channel layout. Channels follow the order in Table 4.3;
/// LFE is last when present. No downmix or loudness adjustment is applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioFormat {
    /// Sample rate in Hz.
    pub sample_rate_hz: u32,
    /// Audio coding mode (`acmod`, 0 through 7).
    pub audio_coding_mode: u8,
    /// Whether the last output channel is LFE.
    pub lfe: bool,
}
impl AudioFormat {
    /// Number of full-bandwidth channels.
    #[must_use]
    pub const fn full_bandwidth_channels(self) -> usize {
        match self.audio_coding_mode {
            0 | 2 => 2,
            1 => 1,
            3 | 4 => 3,
            5 | 6 => 4,
            _ => 5,
        }
    }
    /// Total number of interleaved output channels.
    #[must_use]
    pub const fn channels(self) -> usize {
        self.full_bandwidth_channels() + self.lfe as usize
    }
}

/// Legacy playback metadata from BSI. Codes retain the standard's meaning.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MixMetadata {
    /// Centre downmix level code (4.4.2.4).
    pub center_level: u8,
    /// Surround downmix level code (4.4.2.5).
    pub surround_level: u8,
    /// Dialogue headroom for the main programme and optional second mono programme.
    /// Reserved zero is mapped to 31 (4.4.2.8).
    pub dialogue_normalization: [u8; 2],
}

/// Metadata for a complete decoded frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedFrame {
    /// Metadata for a caller-selected playback gain and downmix policy.
    pub mix: MixMetadata,
    /// Header of the consumed frame.
    pub header: FrameHeader,
    /// Native channel layout and rate.
    pub format: AudioFormat,
    /// Number of encoded bytes consumed from input.
    pub bytes_consumed: usize,
    /// Number of initialized interleaved f32 values (1536 per channel).
    pub samples_written: usize,
}

/// Persistent synthesis state for one elementary stream.
/// Call [`Self::reset`] after a seek or discontinuity.
pub struct Decoder {
    delay: [[DelaySample; 256]; MAX_CHANNELS],
    random: u32,
    format: Option<AudioFormat>,
    #[cfg(feature = "profile")]
    profile_clock: Option<fn() -> u64>,
    #[cfg(feature = "profile")]
    profile: DecodeProfile,
}
/// Cumulative decode-phase timing in caller-defined clock ticks.
#[cfg(feature = "profile")]
#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeProfile {
    pub crc: u64,
    pub bsi: u64,
    pub block_syntax: u64,
    pub allocation: u64,
    pub mantissas: u64,
    pub coupling: u64,
    pub synthesis: u64,
    pub frames: u64,
}
#[cfg(feature = "profile")]
impl DecodeProfile {
    const ZERO: Self = Self {
        crc: 0,
        bsi: 0,
        block_syntax: 0,
        allocation: 0,
        mantissas: 0,
        coupling: 0,
        synthesis: 0,
        frames: 0,
    };
}
#[cfg(feature = "profile")]
fn record_phase(clock: Option<fn() -> u64>, started: Option<u64>, total: &mut u64) {
    if let (Some(clock), Some(started)) = (clock, started) {
        *total = total.saturating_add(clock().saturating_sub(started));
    }
}
impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}
impl Decoder {
    /// Construct a decoder with zero overlap and deterministic dither.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            delay: [[0.0; 256]; MAX_CHANNELS],
            random: 0x6d2b_79f5,
            format: None,
            #[cfg(feature = "profile")]
            profile_clock: None,
            #[cfg(feature = "profile")]
            profile: DecodeProfile::ZERO,
        }
    }
    /// Sets a monotonic clock for phase-level profiling.
    #[cfg(feature = "profile")]
    pub fn set_profile_clock(&mut self, clock: fn() -> u64) {
        self.profile_clock = Some(clock);
    }
    /// Returns and clears cumulative phase-level timings.
    #[cfg(feature = "profile")]
    pub fn take_profile(&mut self) -> DecodeProfile {
        core::mem::take(&mut self.profile)
    }
    /// Discard prior overlap, format, and dither state.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Decode one complete frame to native-channel, interleaved f32 PCM.
    ///
    /// Samples are bounded to [-1, 1]. The caller supplies all storage. Both
    /// CRC regions are checked before syntax parsing. Trailing input is not
    /// consumed. Compression, dialogue normalization and downmix are not applied.
    /// On failure, output and this decoder are unchanged; workspace is scratch.
    ///
    /// # Errors
    /// Returns [`DecodeError`] for corrupt, truncated, inconsistent input,
    /// insufficient output space, or a format change without a reset.
    pub fn decode_frame(
        &mut self,
        input: &[u8],
        output: &mut [f32],
        work: &mut Workspace,
    ) -> Result<DecodedFrame, DecodeError> {
        let (frame, _) = Frame::parse(input).map_err(DecodeError::Header)?;
        #[cfg(feature = "profile")]
        let clock = self.profile_clock;
        #[cfg(feature = "profile")]
        let started = clock.map(|clock| clock());
        check_crc(frame.bytes)?;
        #[cfg(feature = "profile")]
        record_phase(clock, started, &mut self.profile.crc);
        // The final CRC word is outside the syntax reader's view.
        let mut bits = Bits::new(&frame.bytes[..frame.bytes.len() - 2], 48);
        #[cfg(feature = "profile")]
        let started = clock.map(|clock| clock());
        let (format, mix) = parse_bsi(&mut bits, frame.header.sample_rate_hz)?;
        #[cfg(feature = "profile")]
        record_phase(clock, started, &mut self.profile.bsi);
        let count = format.channels() * SAMPLES_PER_FRAME;
        if output.len() < count {
            return Err(DecodeError::OutputTooSmall {
                required: count,
                available: output.len(),
            });
        }
        if self.format.is_some_and(|previous| previous != format) {
            return Err(DecodeError::FormatChanged);
        }
        work.state.reset();
        work.delay = self.delay;
        let mut random = self.random;
        for block in 0..6 {
            work.state.decode_block(
                &mut bits,
                format,
                block,
                &mut random,
                #[cfg(feature = "profile")]
                clock,
                #[cfg(feature = "profile")]
                &mut self.profile,
            )?;
            #[cfg(feature = "profile")]
            let started = clock.map(|clock| clock());
            for channel in 0..format.channels() {
                let index = if channel == format.full_bandwidth_channels() {
                    LFE
                } else {
                    channel
                };
                let mut pcm = [0.0; 256];
                synthesis::transform(
                    &work.state.channels[index].coeff,
                    index != LFE && work.state.short[index],
                    &mut work.delay[channel],
                    &mut pcm,
                );
                for (sample, &value) in pcm.iter().enumerate() {
                    work.pcm[(block * 256 + sample) * format.channels() + channel] = value;
                }
            }
            #[cfg(feature = "profile")]
            record_phase(clock, started, &mut self.profile.synthesis);
        }
        // At least the reserved CRC bit precedes the final CRC word (4.3.5).
        if bits.position >= (frame.bytes.len() - 2) * 8 {
            return invalid(&bits, "missing CRC reserved bit");
        }
        output[..count].copy_from_slice(&work.pcm[..count]);
        self.delay = work.delay;
        self.random = random;
        self.format = Some(format);
        #[cfg(feature = "profile")]
        {
            self.profile.frames += 1;
        }
        Ok(DecodedFrame {
            mix,
            header: frame.header,
            format,
            bytes_consumed: frame.bytes.len(),
            samples_written: count,
        })
    }
}

/// Caller-owned temporary storage. Reuse it across calls. Its contents after
/// an error have no meaning. Platform code can place this on a heap or in static
/// storage; the codec performs no allocation.
///
/// All-zero bytes are a valid initialized workspace, equivalent to `Default`.
/// This is an allocation contract: platforms may initialize aligned storage
/// directly to zero without a workspace-sized stack temporary. The workspace
/// and its nested types contain only integers, floats, booleans, and arrays;
/// they contain no references, pointers, enums, or drop obligations.
pub struct Workspace {
    state: FrameState,
    delay: [[DelaySample; 256]; MAX_CHANNELS],
    pcm: [f32; MAX_CHANNELS * SAMPLES_PER_FRAME],
}
// Fixed caller-owned staging makes failure transactional without allocation.
#[allow(clippy::large_stack_arrays)]
impl Default for Workspace {
    fn default() -> Self {
        Self {
            state: FrameState::default(),
            delay: [[0.0; 256]; MAX_CHANNELS],
            pcm: [0.0; MAX_CHANNELS * SAMPLES_PER_FRAME],
        }
    }
}

fn crc_split(bytes: usize) -> usize {
    let words = bytes / 2;
    ((words / 2) + (words / 8)) * 2
}
// ETSI TS 102 366 V1.4.1, 6.10.1-6.10.2: advance the MSB-first
// x^16 + x^15 + x^2 + 1 remainder by one byte at a time.
#[allow(clippy::cast_possible_truncation)] // The table index is 0..=255.
const CRC_TABLE: [u16; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < table.len() {
        let mut crc = (byte as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x8005 } else { 0 };
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
};
fn residue(data: &[u8]) -> u16 {
    let mut crc = 0_u16;
    for &byte in data {
        let index = usize::from((crc >> 8) as u8 ^ byte);
        crc = (crc << 8) ^ CRC_TABLE[index];
    }
    crc
}
fn check_crc(frame: &[u8]) -> Result<(), DecodeError> {
    let split = crc_split(frame.len());
    if residue(&frame[2..split]) != 0 {
        return Err(DecodeError::CrcMismatch { section: 1 });
    }
    if residue(&frame[split..]) != 0 {
        return Err(DecodeError::CrcMismatch { section: 2 });
    }
    Ok(())
}
fn invalid<T>(bits: &Bits<'_>, field: &'static str) -> Result<T, DecodeError> {
    Err(DecodeError::InvalidSyntax {
        bit: bits.position,
        field,
    })
}
fn small(bits: &mut Bits<'_>, n: usize) -> Result<u8, DecodeError> {
    // All calls request at most eight bits.
    #[allow(clippy::cast_possible_truncation)]
    Ok(bits.read(n)? as u8)
}
fn parse_bsi(
    bits: &mut Bits<'_>,
    sample_rate_hz: u32,
) -> Result<(AudioFormat, MixMetadata), DecodeError> {
    let mode = small(bits, 3)?;
    let center_level = if mode & 1 != 0 && mode != 1 {
        small(bits, 2)?
    } else {
        0
    };
    let surround_level = if mode & 4 != 0 { small(bits, 2)? } else { 0 };
    if mode == 2 {
        bits.skip(2)?;
    }
    let lfe = bits.flag()?;
    let mut dialogue_normalization = [31; 2];
    for level in dialogue_normalization
        .iter_mut()
        .take(if mode == 0 { 2 } else { 1 })
    {
        let code = small(bits, 5)?;
        *level = if code == 0 { 31 } else { code };
        bits.optional(8)?;
        bits.optional(8)?;
        bits.optional(7)?;
    }
    bits.skip(2)?;
    // Annex D replaces these fields with equal-length optional payloads.
    bits.optional(14)?;
    bits.optional(14)?;
    if bits.flag()? {
        let bytes = usize::from(bits.read(6)?) + 1;
        bits.skip(bytes * 8)?;
    }
    Ok((
        AudioFormat {
            sample_rate_hz,
            audio_coding_mode: mode,
            lfe,
        },
        MixMetadata {
            center_level,
            surround_level,
            dialogue_normalization,
        },
    ))
}

// Independent presence and reuse flags follow separate syntax fields.
#[allow(clippy::struct_excessive_bools)]
struct FrameState {
    channels: [Channel; 7],
    bandwidth_end: [usize; 5],
    parameters: Parameters,
    has_parameters: bool,
    has_leak: bool,
    coupling: bool,
    coupled: [bool; 5],
    coupling_start: usize,
    coupling_end: usize,
    band_map: [usize; 18],
    bands: usize,
    coordinates: [[crate::Coefficient; 18]; 5],
    has_coordinates: [bool; 5],
    phase_enabled: bool,
    phase: [bool; 18],
    rematrix: [bool; 4],
    short: [bool; 5],
    dither: [bool; 5],
}
impl Default for FrameState {
    fn default() -> Self {
        Self {
            channels: core::array::from_fn(|_| Channel::default()),
            bandwidth_end: [0; 5],
            parameters: Parameters::default(),
            has_parameters: false,
            has_leak: false,
            coupling: false,
            coupled: [false; 5],
            coupling_start: 0,
            coupling_end: 0,
            band_map: [0; 18],
            bands: 0,
            coordinates: [[0.0; 18]; 5],
            has_coordinates: [false; 5],
            phase_enabled: false,
            phase: [false; 18],
            rematrix: [false; 4],
            short: [false; 5],
            dither: [false; 5],
        }
    }
}

impl FrameState {
    // Reset in place so no FrameState-sized temporary reaches an embedded stack.
    fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.reset();
        }
        self.bandwidth_end.fill(0);
        self.parameters = Parameters::default();
        self.has_parameters = false;
        self.has_leak = false;
        self.coupling = false;
        self.coupled.fill(false);
        self.coupling_start = 0;
        self.coupling_end = 0;
        self.band_map.fill(0);
        self.bands = 0;
        for coordinates in &mut self.coordinates {
            coordinates.fill(0.0);
        }
        self.has_coordinates.fill(false);
        self.phase_enabled = false;
        self.phase.fill(false);
        self.rematrix.fill(false);
        self.short.fill(false);
        self.dither.fill(false);
    }

    #[allow(clippy::too_many_lines)] // Keep the ordered coupling syntax together.
    fn coupling_info(
        &mut self,
        bits: &mut Bits<'_>,
        format: AudioFormat,
        block: usize,
    ) -> Result<(), DecodeError> {
        let nf = format.full_bandwidth_channels();
        if bits.flag()? {
            let previously_active = self.coupling;
            let was_coupled = self.coupled;
            let old_start = self.coupling_start;
            let old_end = self.coupling_end;
            let old_bands = self.bands;
            self.coupling = bits.flag()?;
            self.coupled.fill(false);
            if self.coupling {
                if format.audio_coding_mode <= 1 {
                    return invalid(bits, "coupling in mono or dual mono");
                }
                for flag in &mut self.coupled[..nf] {
                    *flag = bits.flag()?;
                }
                if self.coupled.iter().filter(|&&x| x).count() < 2 {
                    return invalid(bits, "coupling channel count");
                }
                self.phase_enabled = format.audio_coding_mode == 2 && bits.flag()?;
                let begin = usize::from(bits.read(4)?);
                let end = usize::from(bits.read(4)?) + 3;
                if end <= begin {
                    return invalid(bits, "coupling band range");
                }
                self.coupling_start = begin * 12 + 37;
                self.coupling_end = end * 12 + 37;
                self.band_map.fill(0);
                self.bands = 1;
                for sub in 1..end - begin {
                    if !bits.flag()? {
                        self.bands += 1;
                    }
                    self.band_map[sub] = self.bands - 1;
                }
                if !previously_active
                    || old_start != self.coupling_start
                    || old_end != self.coupling_end
                {
                    self.channels[COUPLING].has_exponents = false;
                }
                if !previously_active || old_bands != self.bands {
                    self.has_coordinates.fill(false);
                }
                if !self.phase_enabled {
                    self.phase.fill(false);
                }
            }
            for (ch, &was) in was_coupled.iter().enumerate().take(nf) {
                if !was {
                    self.has_coordinates[ch] = false;
                }
            }
        } else if block == 0 {
            return invalid(bits, "missing initial coupling strategy");
        }
        if self.coupling {
            let mut changed = false;
            for ch in 0..nf {
                if !self.coupled[ch] {
                    continue;
                }
                if bits.flag()? {
                    changed = true;
                    let master = small(bits, 2)? * 3;
                    for band in 0..self.bands {
                        let exp = small(bits, 4)?;
                        let mantissa = bits.read(4)?;
                        #[cfg(feature = "f32-synthesis")]
                        let fraction = if exp == 15 {
                            f32::from(mantissa) / 16.0
                        } else {
                            f32::from(mantissa + 16) / 32.0
                        };
                        #[cfg(not(feature = "f32-synthesis"))]
                        let fraction = if exp == 15 {
                            f64::from(mantissa) / 16.0
                        } else {
                            f64::from(mantissa + 16) / 32.0
                        };
                        self.coordinates[ch][band] = fraction * mantissa::scale(exp + master) * 8.0;
                    }
                    self.has_coordinates[ch] = true;
                } else if !self.has_coordinates[ch] {
                    return invalid(bits, "missing coupling coordinates");
                }
            }
            if self.phase_enabled && changed {
                for flag in &mut self.phase[..self.bands] {
                    *flag = bits.flag()?;
                }
            }
        }
        if format.audio_coding_mode == 2 {
            if bits.flag()? {
                self.rematrix.fill(false);
                let bands = if !self.coupling || self.coupling_start > 61 {
                    4
                } else if self.coupling_start > 37 {
                    3
                } else {
                    2
                };
                for flag in &mut self.rematrix[..bands] {
                    *flag = bits.flag()?;
                }
            } else if block == 0 {
                return invalid(bits, "missing initial rematrix strategy");
            }
        }
        Ok(())
    }

    fn exponents(&mut self, bits: &mut Bits<'_>, format: AudioFormat) -> Result<(), DecodeError> {
        let nf = format.full_bandwidth_channels();
        let mut strategy = [0; 7];
        if self.coupling {
            strategy[COUPLING] = small(bits, 2)?;
        }
        for item in &mut strategy[..nf] {
            *item = small(bits, 2)?;
        }
        if format.lfe {
            strategy[LFE] = small(bits, 1)?;
            self.channels[LFE].end = 7;
        }
        for (ch, &mode) in strategy.iter().enumerate().take(nf) {
            if !self.coupled[ch] && mode != 0 {
                let bandwidth = usize::from(bits.read(6)?);
                if bandwidth > 60 {
                    return invalid(bits, "channel bandwidth");
                }
                self.bandwidth_end[ch] = bandwidth * 3 + 73;
            }
            let end = if self.coupled[ch] {
                self.coupling_start
            } else {
                self.bandwidth_end[ch]
            };
            if end == 0 || (mode == 0 && end != self.channels[ch].end) {
                return invalid(bits, "exponent reuse with changed bandwidth");
            }
            self.channels[ch].end = end;
        }
        if self.coupling {
            self.channels[COUPLING].start = self.coupling_start;
            self.channels[COUPLING].end = self.coupling_end;
            decode_exponents(bits, &mut self.channels[COUPLING], strategy[COUPLING], true)?;
        }
        for (ch, &mode) in strategy.iter().enumerate().take(nf) {
            decode_exponents(bits, &mut self.channels[ch], mode, false)?;
            if mode != 0 {
                bits.skip(2)?;
            } // gainrng does not change mathematical output.
        }
        if format.lfe {
            decode_exponents(bits, &mut self.channels[LFE], strategy[LFE], false)?;
        }
        Ok(())
    }

    fn allocation_info(
        &mut self,
        bits: &mut Bits<'_>,
        format: AudioFormat,
    ) -> Result<(), DecodeError> {
        let nf = format.full_bandwidth_channels();
        if bits.flag()? {
            self.parameters.slow_decay = 15 + 2 * i32::from(bits.read(2)?);
            self.parameters.fast_decay = 63 + 20 * i32::from(bits.read(2)?);
            self.parameters.slow_gain = [0x540, 0x4d8, 0x478, 0x410][usize::from(bits.read(2)?)];
            let code = i32::from(bits.read(2)?);
            self.parameters.knee = if code == 0 { 0 } else { 0x500 + code * 0x200 };
            self.parameters.floor = [0x2f0, 0x2b0, 0x270, 0x230, 0x1f0, 0x170, 0xf0, -0x800]
                [usize::from(bits.read(3)?)];
            self.has_parameters = true;
        } else if !self.has_parameters {
            return invalid(bits, "missing bit allocation parameters");
        }
        if bits.flag()? {
            self.parameters.coarse_snr = i32::from(bits.read(6)?);
            if self.coupling {
                read_snr(bits, &mut self.channels[COUPLING])?;
            }
            for channel in &mut self.channels[..nf] {
                read_snr(bits, channel)?;
            }
            if format.lfe {
                read_snr(bits, &mut self.channels[LFE])?;
            }
        }
        if self.coupling {
            if bits.flag()? {
                self.parameters.fast_leak = i32::from(bits.read(3)?) * 256 + 768;
                self.parameters.slow_leak = i32::from(bits.read(3)?) * 256 + 768;
                self.has_leak = true;
            } else if !self.has_leak {
                return invalid(bits, "missing coupling leak");
            }
        }
        if bits.flag()? {
            let mut modes = [2; 7];
            if self.coupling {
                modes[COUPLING] = small(bits, 2)?;
            }
            for mode in &mut modes[..nf] {
                *mode = small(bits, 2)?;
            }
            if self.coupling {
                read_delta(bits, &mut self.channels[COUPLING], modes[COUPLING])?;
            }
            for (ch, &mode) in modes.iter().enumerate().take(nf) {
                read_delta(bits, &mut self.channels[ch], mode)?;
            }
        }
        if bits.flag()? {
            let count = usize::from(bits.read(9)?);
            bits.skip(count * 8)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)] // The ordered AC-3 block phases share syntax state.
    fn decode_block(
        &mut self,
        bits: &mut Bits<'_>,
        format: AudioFormat,
        block: usize,
        random: &mut u32,
        #[cfg(feature = "profile")] clock: Option<fn() -> u64>,
        #[cfg(feature = "profile")] profile: &mut DecodeProfile,
    ) -> Result<(), DecodeError> {
        #[cfg(feature = "profile")]
        let started = clock.map(|clock| clock());
        let nf = format.full_bandwidth_channels();
        for flag in &mut self.short[..nf] {
            *flag = bits.flag()?;
        }
        for flag in &mut self.dither[..nf] {
            *flag = bits.flag()?;
        }
        bits.optional(8)?;
        if format.audio_coding_mode == 0 {
            bits.optional(8)?;
        }
        self.coupling_info(bits, format, block)?;
        self.exponents(bits, format)?;
        self.allocation_info(bits, format)?;
        #[cfg(feature = "profile")]
        record_phase(clock, started, &mut profile.block_syntax);
        #[cfg(feature = "profile")]
        let started = clock.map(|clock| clock());
        let active =
            |ch: usize| ch < nf || (ch == LFE && format.lfe) || (ch == COUPLING && self.coupling);
        let zero = self.parameters.coarse_snr == 0
            && self
                .channels
                .iter()
                .enumerate()
                .filter(|&(ch, _)| active(ch))
                .all(|(_, ch)| ch.fine_snr == 0);
        let rate = match format.sample_rate_hz {
            48_000 => 0,
            44_100 => 1,
            _ => 2,
        };
        for (index, channel) in self.channels.iter_mut().enumerate() {
            if active(index) {
                if !channel.has_snr {
                    return invalid(bits, "missing SNR offset");
                }
                allocation::allocate(channel, &self.parameters, rate, zero);
                channel.coeff.fill(0.0);
            }
        }
        #[cfg(feature = "profile")]
        record_phase(clock, started, &mut profile.allocation);
        #[cfg(feature = "profile")]
        let started = clock.map(|clock| clock());
        let mut groups = Groups::default();
        let mut coupling_read = false;
        for ch in 0..nf {
            unpack(
                bits,
                &mut groups,
                &mut self.channels[ch],
                self.dither[ch],
                random,
            )?;
            if self.coupled[ch] && !coupling_read {
                unpack(
                    bits,
                    &mut groups,
                    &mut self.channels[COUPLING],
                    false,
                    random,
                )?;
                coupling_read = true;
            }
        }
        if format.lfe {
            unpack(bits, &mut groups, &mut self.channels[LFE], false, random)?;
        }
        #[cfg(feature = "profile")]
        record_phase(clock, started, &mut profile.mantissas);
        #[cfg(feature = "profile")]
        let started = clock.map(|clock| clock());
        if self.coupling {
            for ch in 0..nf {
                if !self.coupled[ch] {
                    continue;
                }
                for bin in self.coupling_start..self.coupling_end {
                    let band = self.band_map[(bin - self.coupling_start) / 12];
                    let coupling = &self.channels[COUPLING];
                    let mut value = if coupling.bap[bin] == 0 && self.dither[ch] {
                        mantissa::noise(random) * mantissa::scale(coupling.exponents[bin])
                    } else {
                        coupling.coeff[bin]
                    };
                    value *= self.coordinates[ch][band];
                    if ch == 1 && self.phase_enabled && self.phase[band] {
                        value = -value;
                    }
                    self.channels[ch].coeff[bin] = value;
                }
            }
        }
        if format.audio_coding_mode == 2 {
            let limit = self.channels[0].end.min(self.channels[1].end);
            for (band, (start, end)) in [(13, 25), (25, 37), (37, 61), (61, 253)]
                .into_iter()
                .enumerate()
            {
                if !self.rematrix[band] {
                    continue;
                }
                for bin in start..end.min(limit) {
                    let a = self.channels[0].coeff[bin];
                    let b = self.channels[1].coeff[bin];
                    self.channels[0].coeff[bin] = a + b;
                    self.channels[1].coeff[bin] = a - b;
                }
            }
        }
        #[cfg(feature = "profile")]
        record_phase(clock, started, &mut profile.coupling);
        Ok(())
    }
}

fn decode_exponents(
    bits: &mut Bits<'_>,
    channel: &mut Channel,
    mode: u8,
    coupling: bool,
) -> Result<(), DecodeError> {
    if mode == 0 {
        return if channel.has_exponents {
            Ok(())
        } else {
            invalid(bits, "exponent reuse without prior data")
        };
    }
    let repeat = 1_usize << (mode - 1);
    let start = channel.start;
    let end = channel.end;
    let mut exponent = i16::from(small(bits, 4)?) * if coupling { 2 } else { 1 };
    let mut bin = start;
    if !coupling {
        channel.exponents[0] = u8::try_from(exponent).unwrap_or(0);
        bin = 1;
    }
    let groups = (end - bin).div_ceil(3 * repeat);
    for _ in 0..groups {
        let group = bits.read(7)?;
        if group >= 125 {
            return invalid(bits, "exponent group");
        }
        for digit in [group / 25, (group / 5) % 5, group % 5] {
            exponent += i16::try_from(digit).unwrap_or(0) - 2;
            if !(0..=24).contains(&exponent) {
                return invalid(bits, "exponent range");
            }
            for _ in 0..repeat {
                if bin < end {
                    channel.exponents[bin] = u8::try_from(exponent).unwrap_or(0);
                }
                bin += 1;
            }
        }
    }
    channel.has_exponents = true;
    Ok(())
}
fn read_snr(bits: &mut Bits<'_>, channel: &mut Channel) -> Result<(), DecodeError> {
    channel.fine_snr = i32::from(bits.read(4)?);
    channel.fast_gain = (i32::from(bits.read(3)?) + 1) * 128;
    channel.has_snr = true;
    Ok(())
}
fn read_delta(bits: &mut Bits<'_>, channel: &mut Channel, mode: u8) -> Result<(), DecodeError> {
    match mode {
        0 if !channel.has_delta => return invalid(bits, "delta reuse without prior data"),
        0 => (),
        1 => {
            channel.delta.fill(0);
            let count = bits.read(3)? + 1;
            let mut band = 0;
            for _ in 0..count {
                band += usize::from(bits.read(5)?);
                let length = usize::from(bits.read(4)?);
                let code = i32::from(bits.read(3)?);
                if band + length > 50 {
                    return invalid(bits, "delta band range");
                }
                let delta = if code >= 4 { code - 3 } else { code - 4 };
                channel.delta[band..band + length].fill(delta * 128);
                band += length;
            }
            channel.has_delta = true;
        }
        2 => {
            channel.delta.fill(0);
            channel.has_delta = true;
        }
        _ => return invalid(bits, "reserved delta mode"),
    }
    Ok(())
}
fn unpack(
    bits: &mut Bits<'_>,
    groups: &mut Groups,
    channel: &mut Channel,
    dither: bool,
    random: &mut u32,
) -> Result<(), DecodeError> {
    for bin in channel.start..channel.end {
        let value = if channel.bap[bin] == 0 && dither {
            mantissa::noise(random)
        } else {
            groups.read(bits, channel.bap[bin])?
        };
        channel.coeff[bin] = value * mantissa::scale(channel.exponents[bin]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Channel, decode_exponents, residue};
    use crate::bits::Bits;

    #[test]
    fn crc_byte_table_matches_bit_serial_remainder() {
        let mut data = [0; 2048];
        let mut state = 0x54a3_951du32;
        for byte in &mut data {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (state >> 24) as u8;
        }
        for len in [0, 1, 2, 17, 255, 1024, data.len()] {
            let mut serial = 0_u16;
            for &byte in &data[..len] {
                serial ^= u16::from(byte) << 8;
                for _ in 0..8 {
                    serial = (serial << 1) ^ if serial & 0x8000 != 0 { 0x8005 } else { 0 };
                }
            }
            assert_eq!(residue(&data[..len]), serial);
        }
    }

    #[test]
    fn expands_all_exponent_strategies_and_coupling_origin() {
        // Absolute 10, then base-5 digits 3,1,2: deltas +1,-1,0.
        let data = [0b1010_1010, 0b0100_0000];
        for (strategy, repeat) in [(1, 1), (2, 2), (3, 4)] {
            let mut channel = Channel::default();
            channel.end = 1 + 3 * repeat;
            let mut bits = Bits::new(&data, 0);
            decode_exponents(&mut bits, &mut channel, strategy, false).unwrap();
            assert_eq!(channel.exponents[0], 10);
            assert!(channel.exponents[1..=repeat].iter().all(|&x| x == 11));
            assert!(
                channel.exponents[1 + repeat..channel.end]
                    .iter()
                    .all(|&x| x == 10)
            );
            assert_eq!(bits.position, 11);
        }
        let mut coupled = Channel::default();
        coupled.start = 37;
        coupled.end = 40;
        decode_exponents(&mut Bits::new(&data, 0), &mut coupled, 1, true).unwrap();
        assert_eq!(&coupled.exponents[37..40], &[21, 20, 20]);
        assert_eq!(coupled.exponents[36], 0);
    }

    #[test]
    fn rejects_exponent_underflow_and_missing_reuse() {
        let mut channel = Channel::default();
        channel.end = 4;
        assert!(decode_exponents(&mut Bits::new(&[], 0), &mut channel, 0, false).is_err());
        assert!(decode_exponents(&mut Bits::new(&[0, 0], 0), &mut channel, 1, false).is_err());
    }

    #[test]
    fn caller_storage_has_a_fixed_bound() {
        assert!(core::mem::size_of::<super::Workspace>() < 80 * 1024);
        assert!(core::mem::size_of::<super::Decoder>() < 13 * 1024);
    }
}
