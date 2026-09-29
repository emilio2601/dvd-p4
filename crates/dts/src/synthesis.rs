//! Scalar 32-band QMF from ETSI TS 102 114 V1.4.1, C.2.5 and D.8.

#[cfg(not(feature = "f32-synthesis"))]
use crate::cosine_tables::COSINE_MODULATION;
#[cfg(feature = "f32-synthesis")]
use crate::cosine_tables::COSINE_MODULATION_F32 as COSINE_MODULATION;
#[cfg(not(feature = "f32-synthesis"))]
use crate::filter_tables;
#[cfg(feature = "f32-synthesis")]
use crate::filter_tables_f32 as filter_tables;
use crate::{CodedSubframe, CoreHeader, MAX_PRIMARY_CHANNELS, Sample, quant_tables};

const SUBBANDS: usize = 32;
const MAX_SUBFRAME_SAMPLES: usize = 32;

#[derive(Clone, Copy)]
struct ChannelState {
    x: [Sample; 512],
    z: [Sample; 64],
}

impl ChannelState {
    const EMPTY: Self = Self {
        x: [0.0; 512],
        z: [0.0; 64],
    };

    fn push(
        &mut self,
        input: &[Sample; SUBBANDS],
        filter: &[Sample; 512],
        output: &mut [Sample; 32],
    ) {
        let mut a = [0.0; 16];
        let mut b = [0.0; 16];
        for k in 0..16 {
            for i in 0..16 {
                a[k] += (input[2 * i] + input[2 * i + 1]) * COSINE_MODULATION[k * 16 + i];
                b[k] += (input[2 * i] + if i == 0 { 0.0 } else { input[2 * i - 1] })
                    * COSINE_MODULATION[256 + k * 16 + i];
            }
            self.x[k] = COSINE_MODULATION[512 + k] * (a[k] + b[k]);
            self.x[31 - k] = COSINE_MODULATION[528 + k] * (a[k] - b[k]);
        }
        for i in 0..32 {
            let k = 31 - i;
            for j in (0..512).step_by(64) {
                self.z[i] += filter[i + j] * (self.x[i + j] - self.x[j + k]);
                self.z[32 + i] += filter[32 + i + j] * (-self.x[i + j] - self.x[j + k]);
            }
            output[i] = self.z[i];
        }
        self.x.copy_within(..480, 32);
        self.z.copy_within(32..64, 0);
        self.z[32..].fill(0.0);
    }
}

/// Failure to synthesize a bounded Core subframe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SynthesisError {
    InvalidChannelCount,
    InvalidSubframeLength,
    OutputTooShort,
    InvalidLfeScale,
}

/// Scalar QMF state for up to five primary channels.
pub struct Synthesis {
    channels: [ChannelState; MAX_PRIMARY_CHANNELS],
    lfe_history: [Sample; 8],
}

impl Default for Synthesis {
    fn default() -> Self {
        Self::new()
    }
}

impl Synthesis {
    #[must_use]
    #[allow(clippy::large_stack_arrays)] // Fixed no_std workspace for five channels.
    pub const fn new() -> Self {
        Self {
            channels: [ChannelState::EMPTY; MAX_PRIMARY_CHANNELS],
            lfe_history: [0.0; 8],
        }
    }

    /// Clear overlap after a seek or stream change.
    pub fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.x.fill(0.0);
            channel.z.fill(0.0);
        }
        self.lfe_history.fill(0.0);
    }

    /// Interpolate one subframe of decimated LFE samples.
    ///
    /// # Errors
    /// Checks LFE coding, scale, and output capacity.
    pub fn synthesize_lfe(
        &mut self,
        header: &CoreHeader,
        coded: &CodedSubframe,
        output: &mut [Sample],
    ) -> Result<usize, SynthesisError> {
        let (factor, filter): (usize, &[Sample; 512]) = match header.lfe_interpolation {
            1 => (128, &filter_tables::LFE_128),
            2 => (64, &filter_tables::LFE_64),
            _ => return Err(SynthesisError::InvalidLfeScale),
        };
        let count = usize::from(coded.lfe_sample_count);
        let total = count * factor;
        if output.len() < total {
            return Err(SynthesisError::OutputTooShort);
        }
        let index = coded
            .lfe_scale_index
            .ok_or(SynthesisError::InvalidLfeScale)?;
        let scale =
            quant_tables::scale(6, index).ok_or(SynthesisError::InvalidLfeScale)? as Sample * 0.035;
        for (n, &sample) in coded.lfe_samples[..count].iter().enumerate() {
            self.lfe_history.copy_within(..7, 1);
            self.lfe_history[0] = Sample::from(sample) * scale;
            for k in 0..factor {
                let mut value = 0.0;
                for j in 0..512 / factor {
                    value += self.lfe_history[j] * filter[k + j * factor];
                }
                // The interpolated LFE value has eight fractional bits relative
                // to the primary-channel PCM unit (ETSI 5.5 and D.8).
                output[n * factor + k] = value / 256.0;
            }
        }
        Ok(total)
    }

    /// Reconstruct interleaved primary-channel PCM from one dequantized subframe.
    /// Returns the number of sample frames written. The output remains in the
    /// specification's primary-channel units before playback gain and clipping.
    ///
    /// # Errors
    /// Checks channel count, subframe length, and output capacity.
    pub fn synthesize(
        &mut self,
        header: &CoreHeader,
        subsubframes: u8,
        subbands: &[[[Sample; MAX_SUBFRAME_SAMPLES]; SUBBANDS]; MAX_PRIMARY_CHANNELS],
        output: &mut [Sample],
    ) -> Result<usize, SynthesisError> {
        let count = usize::from(header.primary_channels);
        if count == 0 || count > MAX_PRIMARY_CHANNELS {
            return Err(SynthesisError::InvalidChannelCount);
        }
        if !(1..=4).contains(&subsubframes) {
            return Err(SynthesisError::InvalidSubframeLength);
        }
        let sample_frames = usize::from(subsubframes) * 8 * SUBBANDS;
        if output.len() < sample_frames * count {
            return Err(SynthesisError::OutputTooShort);
        }
        let filter = if header.perfect_reconstruction_filter {
            &filter_tables::PERFECT_QMF
        } else {
            &filter_tables::NONPERFECT_QMF
        };
        for slot in 0..usize::from(subsubframes) * 8 {
            for (ch, state) in self.channels[..count].iter_mut().enumerate() {
                let mut input = [0.0; SUBBANDS];
                for (band, value) in input.iter_mut().enumerate() {
                    *value = subbands[ch][band][slot];
                }
                let mut samples = [0.0; 32];
                state.push(&input, filter, &mut samples);
                for (index, value) in samples.into_iter().enumerate() {
                    output[(slot * 32 + index) * count + ch] = value;
                }
            }
        }
        Ok(sample_frames)
    }
}
