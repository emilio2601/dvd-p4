//! Core subframe side information from ETSI TS 102 114 V1.4.1, 5.4.1.
use crate::{CoreHeader, MAX_PRIMARY_CHANNELS, bits::Bits};

const MAX_SUBBANDS: usize = 32;

// (code length, codeword), in increasing allocation index order. ETSI TS
// 102 114 V1.4.1, D.5.6, Tables A12 through E12. The value is index+1.
const ALLOCATION_CODES: [[(u8, u16); 12]; 5] = [
    [
        (1, 0),
        (2, 2),
        (3, 6),
        (4, 14),
        (5, 30),
        (6, 62),
        (8, 255),
        (8, 254),
        (9, 507),
        (9, 506),
        (9, 505),
        (9, 504),
    ],
    [
        (1, 1),
        (2, 0),
        (3, 2),
        (5, 15),
        (5, 12),
        (6, 29),
        (7, 57),
        (7, 56),
        (7, 55),
        (7, 54),
        (7, 53),
        (7, 52),
    ],
    [
        (2, 0),
        (3, 7),
        (3, 5),
        (3, 4),
        (3, 2),
        (4, 13),
        (4, 12),
        (4, 6),
        (5, 15),
        (6, 29),
        (7, 57),
        (7, 56),
    ],
    [
        (2, 3),
        (2, 2),
        (2, 0),
        (3, 2),
        (4, 6),
        (5, 14),
        (6, 30),
        (7, 62),
        (8, 126),
        (9, 254),
        (10, 511),
        (10, 510),
    ],
    [
        (1, 1),
        (2, 0),
        (3, 2),
        (4, 6),
        (5, 14),
        (7, 63),
        (7, 61),
        (8, 124),
        (8, 121),
        (8, 120),
        (9, 251),
        (9, 250),
    ],
];

// Transition locations 0..3. ETSI V1.4.1, D.5.2, Tables A4 through D4.
const TRANSITION_CODES: [[(u8, u16); 4]; 4] = [
    [(1, 0), (2, 2), (3, 6), (3, 7)],
    [(2, 2), (3, 6), (3, 7), (1, 0)],
    [(3, 6), (3, 7), (1, 0), (2, 2)],
    [(2, 0), (2, 1), (2, 2), (2, 3)],
];

fn code<const N: usize>(bits: &mut Bits<'_>, table: &[(u8, u16); N]) -> Result<u8, SideError> {
    let mut value = 0_u16;
    let max_width = table.iter().map(|entry| entry.0).max().unwrap_or(0);
    for width in 1..=max_width {
        value = (value << 1)
            | u16::try_from(bits.read(1).map_err(|_| SideError::Truncated)?)
                .map_err(|_| SideError::InvalidCodeword)?;
        for (index, &(length, word)) in table.iter().enumerate() {
            if length == width && word == value {
                return u8::try_from(index).map_err(|_| SideError::InvalidCodeword);
            }
        }
    }
    Err(SideError::InvalidCodeword)
}

/// One subframe's controls before its coded sample arrays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubframeSideInfo {
    pub subsubframes: u8,
    pub partial_samples: u8,
    pub predictor_modes: [[bool; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    pub predictor_indices: [[Option<u16>; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    pub allocation: [[u8; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    pub transitions: [[u8; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    pub scale_indices: [[[Option<u8>; 2]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    pub dynamic_range_index: Option<u8>,
    /// First bit of this subframe's coded sample arrays.
    pub audio_bit_offset: usize,
}

/// Invalid or unsupported subframe syntax.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SideError {
    Truncated,
    InvalidAllocation,
    InvalidCodeword,
    UnsupportedScaleCodebook,
    UnsupportedJointCoding,
    UnexpectedPartialSubframe,
}

impl SubframeSideInfo {
    /// Parse the first subframe's side information from a complete Core frame.
    ///
    /// Joint coding and Huffman scale factors are rejected until those syntax
    /// paths are implemented.
    ///
    /// # Errors
    /// Rejects truncated, reserved, or unsupported side information.
    #[allow(clippy::too_many_lines)] // Syntax follows the transmitted field groups.
    #[allow(clippy::cast_possible_truncation)] // Every cast follows a bounded bit read.
    pub fn parse_first(bytes: &[u8], header: &CoreHeader) -> Result<Self, SideError> {
        Self::parse_at(bytes, header, header.subframe_bit_offset)
    }

    /// Parse one subframe at its bit offset in a complete Core frame.
    ///
    /// # Errors
    /// Rejects truncated, reserved, or unsupported side information.
    #[allow(clippy::too_many_lines)] // Syntax follows the transmitted field groups.
    #[allow(clippy::cast_possible_truncation)] // Every cast follows a bounded bit read.
    pub fn parse_at(bytes: &[u8], header: &CoreHeader, offset: usize) -> Result<Self, SideError> {
        let mut bits = Bits::new(bytes);
        bits.set_offset(offset).map_err(|_| SideError::Truncated)?;
        let count = usize::from(header.primary_channels);
        let subsubframes = bits.read(2).map_err(|_| SideError::Truncated)? as u8 + 1;
        let partial_samples = bits.read(3).map_err(|_| SideError::Truncated)? as u8;
        if partial_samples != 0 {
            return Err(SideError::UnexpectedPartialSubframe);
        }
        let mut predictor_modes = [[false; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS];
        let mut predictor_indices = [[None; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS];
        let mut allocation = [[0; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS];
        let mut transitions = [[0; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS];
        let mut scale_indices = [[[None; 2]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS];
        for (ch, modes) in predictor_modes[..count].iter_mut().enumerate() {
            for mode in &mut modes[..usize::from(header.channels[ch].active_subbands)] {
                *mode = bits.read(1).map_err(|_| SideError::Truncated)? != 0;
            }
        }
        for (ch, indices) in predictor_indices[..count].iter_mut().enumerate() {
            for (band, index) in indices[..usize::from(header.channels[ch].active_subbands)]
                .iter_mut()
                .enumerate()
            {
                if predictor_modes[ch][band] {
                    *index = Some(bits.read(12).map_err(|_| SideError::Truncated)? as u16);
                }
            }
        }
        for (ch, bands) in allocation[..count].iter_mut().enumerate() {
            let channel = &header.channels[ch];
            for value in &mut bands[..usize::from(channel.high_frequency_vq_start)] {
                *value = match channel.allocation_codebook {
                    0..=4 => {
                        code(
                            &mut bits,
                            &ALLOCATION_CODES[usize::from(channel.allocation_codebook)],
                        )? + 1
                    }
                    5 => bits.read(4).map_err(|_| SideError::Truncated)? as u8,
                    6 => bits.read(5).map_err(|_| SideError::Truncated)? as u8,
                    _ => return Err(SideError::InvalidAllocation),
                };
                if *value > 26 {
                    return Err(SideError::InvalidAllocation);
                }
            }
        }
        if subsubframes > 1 {
            for (ch, bands) in transitions[..count].iter_mut().enumerate() {
                let channel = &header.channels[ch];
                for (band, value) in bands[..usize::from(channel.high_frequency_vq_start)]
                    .iter_mut()
                    .enumerate()
                {
                    if allocation[ch][band] != 0 {
                        *value = code(
                            &mut bits,
                            &TRANSITION_CODES[usize::from(channel.transient_codebook)],
                        )?;
                    }
                }
            }
        }
        for (ch, scales) in scale_indices[..count].iter_mut().enumerate() {
            let channel = &header.channels[ch];
            let width = match channel.scale_codebook {
                5 => 6,
                6 => 7,
                _ => return Err(SideError::UnsupportedScaleCodebook),
            };
            for (band, pair) in scales[..usize::from(channel.active_subbands)]
                .iter_mut()
                .enumerate()
            {
                if band >= usize::from(channel.high_frequency_vq_start) || allocation[ch][band] != 0
                {
                    pair[0] = Some(bits.read(width).map_err(|_| SideError::Truncated)? as u8);
                    if transitions[ch][band] != 0 {
                        pair[1] = Some(bits.read(width).map_err(|_| SideError::Truncated)? as u8);
                    }
                }
            }
            if channel.joint_source.is_some() {
                return Err(SideError::UnsupportedJointCoding);
            }
        }
        let dynamic_range_index = if header.dynamic_range {
            Some(bits.read(8).map_err(|_| SideError::Truncated)? as u8)
        } else {
            None
        };
        if header.frame.has_header_crc {
            bits.read(16).map_err(|_| SideError::Truncated)?;
        }
        Ok(Self {
            subsubframes,
            partial_samples,
            predictor_modes,
            predictor_indices,
            allocation,
            transitions,
            scale_indices,
            dynamic_range_index,
            audio_bit_offset: bits.offset(),
        })
    }
}
