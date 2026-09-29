//! Core coded sample arrays from ETSI TS 102 114 V1.4.1, 5.5, Table 5-29.

use crate::{
    CoreHeader, MAX_PRIMARY_CHANNELS, SubframeSideInfo, bits::Bits, quant_tables,
    sample::SampleError,
};

const MAX_SUBBANDS: usize = 32;
const MAX_SUBFRAME_SAMPLES: usize = 32;
const MAX_LFE_SAMPLES: usize = 16;

/// Eight-sample subband groups from one Core subframe, before dequantization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodedSubframe {
    pub sample_indices: [[[i32; MAX_SUBFRAME_SAMPLES]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    pub vq_indices: [[Option<u16>; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    pub lfe_samples: [i8; MAX_LFE_SAMPLES],
    pub lfe_sample_count: u8,
    pub lfe_scale_index: Option<u8>,
    pub end_bit_offset: usize,
}

/// Invalid coded sample arrays or unsupported subframe shape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubframeError {
    Truncated,
    Sample(SampleError),
    InvalidSyncword,
    InvalidSubbandCount,
}

/// Unsupported or invalid sample reconstruction controls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantError {
    MissingScale,
    InvalidScale,
    UnsupportedPrediction,
    UnsupportedVectorQuantization,
}

impl CodedSubframe {
    /// Convert the coded indexes to scalar subband samples.
    ///
    /// The caller owns the workspace. The current scalar path accepts subbands
    /// without ADPCM or high-frequency vector quantization.
    ///
    /// # Errors
    /// Rejects a missing or invalid scale or an unsupported coded subband.
    pub fn dequantize(
        &self,
        header: &CoreHeader,
        side: &SubframeSideInfo,
        output: &mut [[[f64; MAX_SUBFRAME_SAMPLES]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    ) -> Result<(), QuantError> {
        output.fill([[0.0; MAX_SUBFRAME_SAMPLES]; MAX_SUBBANDS]);
        let count = usize::from(header.primary_channels);
        for (ch, bands) in output[..count].iter_mut().enumerate() {
            let channel = &header.channels[ch];
            if channel.high_frequency_vq_start < channel.active_subbands {
                return Err(QuantError::UnsupportedVectorQuantization);
            }
            for (band, values) in bands[..usize::from(channel.high_frequency_vq_start)]
                .iter_mut()
                .enumerate()
            {
                let allocation = side.allocation[ch][band];
                if allocation == 0 {
                    continue;
                }
                if side.predictor_modes[ch][band] {
                    return Err(QuantError::UnsupportedPrediction);
                }
                let step = quant_tables::step(allocation).ok_or(QuantError::InvalidScale)?;
                let adjustment = if allocation <= 10 {
                    match channel.adjustment_indices[usize::from(allocation - 1)] {
                        Some(0) | None => 1.0,
                        Some(1) => 1.125,
                        Some(2) => 1.25,
                        Some(3) => 1.4375,
                        _ => return Err(QuantError::InvalidScale),
                    }
                } else {
                    1.0
                };
                for subsubframe in 0..usize::from(side.subsubframes) {
                    let transition = side.transitions[ch][band];
                    let scale_slot =
                        usize::from(transition != 0 && subsubframe >= usize::from(transition));
                    let index = side.scale_indices[ch][band][scale_slot]
                        .or(side.scale_indices[ch][band][0])
                        .ok_or(QuantError::MissingScale)?;
                    let scale = quant_tables::scale(channel.scale_codebook, index)
                        .ok_or(QuantError::InvalidScale)?;
                    let factor = step * f64::from(scale) * adjustment;
                    for (out, &index) in
                        values[subsubframe * 8..subsubframe * 8 + 8].iter_mut().zip(
                            self.sample_indices[ch][band][subsubframe * 8..subsubframe * 8 + 8]
                                .iter(),
                        )
                    {
                        *out = f64::from(index) * factor;
                    }
                }
            }
        }
        Ok(())
    }

    /// Unpack the first Core subframe's coded sample indexes and validate DSYNC.
    ///
    /// # Errors
    /// Rejects a truncated or invalid coded sample array or sync word.
    #[allow(clippy::large_stack_arrays)] // no_std callers own fixed Core storage.
    pub fn parse_first(
        frame: &[u8],
        header: &CoreHeader,
        side: &SubframeSideInfo,
    ) -> Result<Self, SubframeError> {
        Self::parse(frame, header, side)
    }

    /// Unpack one Core subframe's coded sample indexes and validate DSYNC.
    ///
    /// # Errors
    /// Rejects a truncated or invalid coded sample array or sync word.
    #[allow(clippy::large_stack_arrays)] // no_std callers own fixed Core storage.
    pub fn parse(
        frame: &[u8],
        header: &CoreHeader,
        side: &SubframeSideInfo,
    ) -> Result<Self, SubframeError> {
        if frame.len() < header.frame.frame_len {
            return Err(SubframeError::Truncated);
        }
        let frame = &frame[..header.frame.frame_len];
        let mut bits = Bits::new(frame);
        bits.set_offset(side.audio_bit_offset)
            .map_err(|_| SubframeError::Truncated)?;
        let mut vq_indices = [[None; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS];
        for (ch, indices) in vq_indices[..usize::from(header.primary_channels)]
            .iter_mut()
            .enumerate()
        {
            let channel = &header.channels[ch];
            let start = usize::from(channel.high_frequency_vq_start);
            let end = usize::from(channel.active_subbands);
            if start > end || end > MAX_SUBBANDS {
                return Err(SubframeError::InvalidSubbandCount);
            }
            for index in &mut indices[start..end] {
                *index = Some(
                    u16::try_from(bits.read(10).map_err(|_| SubframeError::Truncated)?)
                        .map_err(|_| SubframeError::Truncated)?,
                );
            }
        }
        let mut lfe_samples = [0; MAX_LFE_SAMPLES];
        let lfe_sample_count =
            usize::from(header.lfe_interpolation) * 2 * usize::from(side.subsubframes);
        if lfe_sample_count > MAX_LFE_SAMPLES {
            return Err(SubframeError::Truncated);
        }
        for sample in &mut lfe_samples[..lfe_sample_count] {
            *sample = u8::try_from(bits.read(8).map_err(|_| SubframeError::Truncated)?)
                .map_err(|_| SubframeError::Truncated)?
                .cast_signed();
        }
        let lfe_scale_index = if lfe_sample_count != 0 {
            Some(
                u8::try_from(bits.read(8).map_err(|_| SubframeError::Truncated)?)
                    .map_err(|_| SubframeError::Truncated)?,
            )
        } else {
            None
        };
        let mut sample_indices = [[[0; MAX_SUBFRAME_SAMPLES]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS];
        let mut offset = bits.offset();
        for subsubframe in 0..usize::from(side.subsubframes) {
            for (ch, bands) in sample_indices[..usize::from(header.primary_channels)]
                .iter_mut()
                .enumerate()
            {
                let channel = &header.channels[ch];
                for (band, samples) in bands[..usize::from(channel.high_frequency_vq_start)]
                    .iter_mut()
                    .enumerate()
                {
                    let allocation = side.allocation[ch][band];
                    let selector = if (1..=10).contains(&allocation) {
                        channel.quantizer_selectors[usize::from(allocation - 1)]
                    } else {
                        0
                    };
                    samples[subsubframe * 8..subsubframe * 8 + 8].copy_from_slice(
                        &crate::read_sample_indices(frame, &mut offset, allocation, selector)
                            .map_err(SubframeError::Sample)?,
                    );
                }
            }
            if header.per_subsubframe_sync || subsubframe + 1 == usize::from(side.subsubframes) {
                bits.set_offset(offset)
                    .map_err(|_| SubframeError::Truncated)?;
                if bits.read(16).map_err(|_| SubframeError::Truncated)? != 0xffff {
                    return Err(SubframeError::InvalidSyncword);
                }
                offset = bits.offset();
            }
        }
        Ok(Self {
            sample_indices,
            vq_indices,
            lfe_samples,
            lfe_sample_count: u8::try_from(lfe_sample_count)
                .map_err(|_| SubframeError::Truncated)?,
            lfe_scale_index,
            end_bit_offset: offset,
        })
    }
}
