//! Core frame coding header from ETSI TS 102 114 V1.4.1, 5.3.1–5.3.2.
use crate::{FrameHeader, bits::Bits};

pub const MAX_PRIMARY_CHANNELS: usize = 5;

/// One primary channel's coding-header controls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChannelHeader {
    pub active_subbands: u8,
    pub high_frequency_vq_start: u8,
    pub joint_source: Option<u8>,
    pub transient_codebook: u8,
    pub scale_codebook: u8,
    pub allocation_codebook: u8,
    /// Index selector for quantizers 1–10. Quantizers 11–26 use zero.
    pub quantizer_selectors: [u8; 10],
    /// Optional codeword adjustment index for quantizers 1–10.
    pub adjustment_indices: [Option<u8>; 10],
}

impl ChannelHeader {
    const EMPTY: Self = Self {
        active_subbands: 0,
        high_frequency_vq_start: 0,
        joint_source: None,
        transient_codebook: 0,
        scale_codebook: 0,
        allocation_codebook: 0,
        quantizer_selectors: [0; 10],
        adjustment_indices: [None; 10],
    };
}

/// Frame-wide controls and validated coding-header location.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // Each flag is an independent coded field.
pub struct CoreHeader {
    pub frame: FrameHeader,
    pub subframes: u8,
    pub primary_channels: u8,
    pub channels: [ChannelHeader; MAX_PRIMARY_CHANNELS],
    pub lfe_interpolation: u8,
    pub dynamic_range: bool,
    pub embedded_time: bool,
    pub auxiliary_data: bool,
    pub extension: Option<u8>,
    pub per_subsubframe_sync: bool,
    pub predictor_history: bool,
    pub perfect_reconstruction_filter: bool,
    pub encoder_revision: u8,
    pub source_pcm_resolution: u8,
    pub front_sum_difference: bool,
    pub surround_sum_difference: bool,
    pub dialogue_gain_db: i8,
    /// First bit after the primary audio coding header and optional CRC.
    pub subframe_bit_offset: usize,
}

/// The frame prefix or coding header is invalid for the Core decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeaderError {
    Frame(crate::Error),
    Truncated,
    ReservedField,
    UnsupportedRevision,
    InvalidChannelCount,
    InvalidSubbandCount,
    InvalidJointSource,
}

impl CoreHeader {
    /// Parse all frame and primary coding-header fields before the first subframe.
    ///
    /// # Errors
    /// Rejects truncated frames, reserved fields, and arrangements that cannot
    /// be represented by the fixed five-primary-channel Core workspace.
    #[allow(clippy::cast_possible_truncation)] // Every converted field is at most five bits.
    #[allow(clippy::too_many_lines)] // Parsing follows the transmitted field groups.
    pub fn parse(bytes: &[u8]) -> Result<Self, HeaderError> {
        let frame = FrameHeader::parse(bytes).map_err(HeaderError::Frame)?;
        if bytes.len() < frame.frame_len {
            return Err(HeaderError::Truncated);
        }
        let mut bits = Bits::new(&bytes[..frame.frame_len]);
        // Skip the independently validated fields through RATE.
        bits.read(32).map_err(|_| HeaderError::Truncated)?;
        bits.read(32).map_err(|_| HeaderError::Truncated)?;
        bits.read(11).map_err(|_| HeaderError::Truncated)?;
        let fixed = bits.read(1).map_err(|_| HeaderError::Truncated)?;
        if fixed != 0 {
            return Err(HeaderError::ReservedField);
        }
        let dynamic_range = bits.read(1).map_err(|_| HeaderError::Truncated)? != 0;
        let embedded_time = bits.read(1).map_err(|_| HeaderError::Truncated)? != 0;
        let auxiliary_data = bits.read(1).map_err(|_| HeaderError::Truncated)? != 0;
        bits.read(1).map_err(|_| HeaderError::Truncated)?; // HDCD
        let extension_id = bits.read(3).map_err(|_| HeaderError::Truncated)? as u8;
        let extension =
            (bits.read(1).map_err(|_| HeaderError::Truncated)? != 0).then_some(extension_id);
        let per_subsubframe_sync = bits.read(1).map_err(|_| HeaderError::Truncated)? != 0;
        let lfe_interpolation = bits.read(2).map_err(|_| HeaderError::Truncated)? as u8;
        if lfe_interpolation == 3 {
            return Err(HeaderError::ReservedField);
        }
        let predictor_history = bits.read(1).map_err(|_| HeaderError::Truncated)? != 0;
        if frame.has_header_crc {
            bits.read(16).map_err(|_| HeaderError::Truncated)?;
        }
        let perfect_reconstruction_filter = bits.read(1).map_err(|_| HeaderError::Truncated)? != 0;
        let encoder_revision = bits.read(4).map_err(|_| HeaderError::Truncated)? as u8;
        if encoder_revision > 7 {
            return Err(HeaderError::UnsupportedRevision);
        }
        bits.read(2).map_err(|_| HeaderError::Truncated)?; // Copy history
        let source_pcm_resolution = bits.read(3).map_err(|_| HeaderError::Truncated)? as u8;
        if !matches!(source_pcm_resolution, 0..=3 | 5 | 6) {
            return Err(HeaderError::ReservedField);
        }
        let front_sum_difference = bits.read(1).map_err(|_| HeaderError::Truncated)? != 0;
        let surround_sum_difference = bits.read(1).map_err(|_| HeaderError::Truncated)? != 0;
        let dialogue_code = bits.read(4).map_err(|_| HeaderError::Truncated)? as i8;
        let dialogue_gain_db = match encoder_revision {
            6 => -16 - dialogue_code,
            7 => -dialogue_code,
            _ => 0,
        };
        // ETSI 5.3.2, Table 5-21. Fields are transmitted by field across all
        // primary channels, not as consecutive per-channel records.
        let subframes = bits.read(4).map_err(|_| HeaderError::Truncated)? as u8 + 1;
        let primary_channels = bits.read(3).map_err(|_| HeaderError::Truncated)? as u8 + 1;
        if usize::from(primary_channels) > MAX_PRIMARY_CHANNELS {
            return Err(HeaderError::InvalidChannelCount);
        }
        let count = usize::from(primary_channels);
        let mut channels = [ChannelHeader::EMPTY; MAX_PRIMARY_CHANNELS];
        for channel in &mut channels[..count] {
            channel.active_subbands = bits.read(5).map_err(|_| HeaderError::Truncated)? as u8 + 2;
            if channel.active_subbands > 32 {
                return Err(HeaderError::InvalidSubbandCount);
            }
        }
        for channel in &mut channels[..count] {
            channel.high_frequency_vq_start =
                bits.read(5).map_err(|_| HeaderError::Truncated)? as u8 + 1;
        }
        for channel in &channels[..count] {
            if channel.high_frequency_vq_start > channel.active_subbands {
                return Err(HeaderError::InvalidSubbandCount);
            }
        }
        for (index, channel) in channels[..count].iter_mut().enumerate() {
            let source = bits.read(3).map_err(|_| HeaderError::Truncated)? as u8;
            if source != 0 && usize::from(source) > index {
                return Err(HeaderError::InvalidJointSource);
            }
            channel.joint_source = if source == 0 { None } else { Some(source - 1) };
        }
        for channel in &mut channels[..count] {
            channel.transient_codebook = bits.read(2).map_err(|_| HeaderError::Truncated)? as u8;
        }
        for channel in &mut channels[..count] {
            channel.scale_codebook = bits.read(3).map_err(|_| HeaderError::Truncated)? as u8;
            if channel.scale_codebook == 7 {
                return Err(HeaderError::ReservedField);
            }
        }
        for channel in &mut channels[..count] {
            channel.allocation_codebook = bits.read(3).map_err(|_| HeaderError::Truncated)? as u8;
            if channel.allocation_codebook == 7 {
                return Err(HeaderError::ReservedField);
            }
        }
        for quantizer in 0..10 {
            let width = match quantizer {
                0 => 1,
                1..=4 => 2,
                _ => 3,
            };
            for channel in &mut channels[..count] {
                channel.quantizer_selectors[quantizer] =
                    bits.read(width).map_err(|_| HeaderError::Truncated)? as u8;
            }
        }
        for quantizer in 0..10 {
            let no_adjustment = match quantizer {
                0 => 1,
                1..=4 => 3,
                _ => 7,
            };
            for channel in &mut channels[..count] {
                if channel.quantizer_selectors[quantizer] < no_adjustment {
                    channel.adjustment_indices[quantizer] =
                        Some(bits.read(2).map_err(|_| HeaderError::Truncated)? as u8);
                }
            }
        }
        if frame.has_header_crc {
            bits.read(16).map_err(|_| HeaderError::Truncated)?;
        }
        Ok(Self {
            frame,
            subframes,
            primary_channels,
            channels,
            lfe_interpolation,
            dynamic_range,
            embedded_time,
            auxiliary_data,
            extension,
            per_subsubframe_sync,
            predictor_history,
            perfect_reconstruction_filter,
            encoder_revision,
            source_pcm_resolution,
            front_sum_difference,
            surround_sum_difference,
            dialogue_gain_db,
            subframe_bit_offset: bits.offset(),
        })
    }
}
