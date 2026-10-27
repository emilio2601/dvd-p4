//! Core coded sample arrays from ETSI TS 102 114 V1.4.1, 5.5, Table 5-29.

use crate::{
    CoreHeader, MAX_PRIMARY_CHANNELS, Sample, SubframeSideInfo, bits::Bits, quant_tables,
    sample::SampleError, vq_tables,
};

const MAX_SUBBANDS: usize = 32;
const MAX_SUBFRAME_SAMPLES: usize = 32;
const MAX_LFE_SAMPLES: usize = 16;

fn sum_difference(left: &mut [[Sample; 32]; 32], right: &mut [[Sample; 32]; 32]) {
    for (left_band, right_band) in left.iter_mut().zip(right.iter_mut()) {
        for (sum, difference) in left_band.iter_mut().zip(right_band.iter_mut()) {
            let original_sum = *sum;
            *sum = original_sum + *difference;
            *difference = original_sum - *difference;
        }
    }
}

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

/// Coded sample array or subframe-shape parse error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubframeError {
    Truncated,
    Sample(SampleError),
    InvalidSyncword,
    InvalidSubbandCount,
}

/// Sample reconstruction control error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantError {
    MissingScale,
    InvalidScale,
    MissingPredictorIndex,
    MissingVectorIndex,
    InvalidJointSource,
    InvalidSumDifferenceChannels,
}

fn sum_difference_pair(
    output: &mut [[[Sample; 32]; 32]; MAX_PRIMARY_CHANNELS],
    count: usize,
    left: usize,
    right: usize,
) -> Result<(), QuantError> {
    if left >= right || right >= count {
        return Err(QuantError::InvalidSumDifferenceChannels);
    }
    let (earlier, later) = output.split_at_mut(right);
    sum_difference(&mut earlier[left], &mut later[0]);
    Ok(())
}

/// Four reconstructed samples per channel and subband for Core ADPCM.
/// ETSI TS 102 114 V1.4.1, 5.3.1 (HFLAG) and C.2.2.
pub struct PredictionState {
    history: [[[Sample; 4]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
}

impl Default for PredictionState {
    fn default() -> Self {
        Self::new()
    }
}

impl PredictionState {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            history: [[[0.0; 4]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
        }
    }

    /// Clear the preceding frame when HFLAG is zero.
    pub fn start_frame(&mut self, carry_history: bool) {
        if !carry_history {
            self.history = [[[0.0; 4]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS];
        }
    }
}

impl CodedSubframe {
    /// Empty reusable coded subframe storage.
    #[must_use]
    #[allow(clippy::large_stack_arrays)] // Caller can place this value in external storage.
    pub const fn empty() -> Self {
        Self {
            sample_indices: [[[0; MAX_SUBFRAME_SAMPLES]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
            vq_indices: [[None; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
            lfe_samples: [0; MAX_LFE_SAMPLES],
            lfe_sample_count: 0,
            lfe_scale_index: None,
            end_bit_offset: 0,
        }
    }

    /// Convert the coded indexes to scalar subband samples.
    ///
    /// The caller owns the workspace. This convenience entry point begins with
    /// zero predictor history. Use `dequantize_with_history` for later subframes.
    ///
    /// # Errors
    /// Checks scales and coded subband controls.
    pub fn dequantize(
        &self,
        header: &CoreHeader,
        side: &SubframeSideInfo,
        output: &mut [[[Sample; MAX_SUBFRAME_SAMPLES]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
    ) -> Result<(), QuantError> {
        self.dequantize_with_history(header, side, output, &mut PredictionState::new())
    }

    /// Convert coded indexes and preserve predictor history across subframes.
    /// Call `PredictionState::start_frame` once before the first subframe.
    ///
    /// # Errors
    /// Checks reconstruction controls.
    #[allow(clippy::too_many_lines)] // The stages follow the Core reconstruction order.
    pub fn dequantize_with_history(
        &self,
        header: &CoreHeader,
        side: &SubframeSideInfo,
        output: &mut [[[Sample; MAX_SUBFRAME_SAMPLES]; MAX_SUBBANDS]; MAX_PRIMARY_CHANNELS],
        state: &mut PredictionState,
    ) -> Result<(), QuantError> {
        output.fill([[0.0; MAX_SUBFRAME_SAMPLES]; MAX_SUBBANDS]);
        let count = usize::from(header.primary_channels);
        for (ch, bands) in output[..count].iter_mut().enumerate() {
            let channel = &header.channels[ch];
            for (band, values) in bands[..usize::from(channel.high_frequency_vq_start)]
                .iter_mut()
                .enumerate()
            {
                let allocation = side.allocation[ch][band];
                let step = quant_tables::step(allocation).ok_or(QuantError::InvalidScale)?;
                let adjustment = if (1..=10).contains(&allocation) {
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
                    #[allow(clippy::cast_precision_loss)] // D.1 scales are below 2^23.
                    let factor = if allocation == 0 {
                        0.0
                    } else {
                        let index = side.scale_indices[ch][band][scale_slot]
                            .or(side.scale_indices[ch][band][0])
                            .ok_or(QuantError::MissingScale)?;
                        let scale = quant_tables::scale(channel.scale_codebook, index)
                            .ok_or(QuantError::InvalidScale)?;
                        step * (scale as Sample) * adjustment
                    };
                    for (out, &index) in
                        values[subsubframe * 8..subsubframe * 8 + 8].iter_mut().zip(
                            self.sample_indices[ch][band][subsubframe * 8..subsubframe * 8 + 8]
                                .iter(),
                        )
                    {
                        // Parsed direct indexes use at most 23 bits.
                        #[allow(clippy::cast_precision_loss)]
                        let sample = index as Sample;
                        *out = sample * factor;
                    }
                }
                let predictor = if side.predictor_modes[ch][band] {
                    Some(
                        vq_tables::ADPCM_PREDICTOR_COEFFICIENTS_Q13[usize::from(
                            side.predictor_indices[ch][band]
                                .ok_or(QuantError::MissingPredictorIndex)?,
                        )],
                    )
                } else {
                    None
                };
                for value in values.iter_mut().take(usize::from(side.subsubframes) * 8) {
                    let history = &mut state.history[ch][band];
                    if let Some(coefficients) = predictor {
                        for (coefficient, previous) in coefficients.iter().zip(history.iter()) {
                            *value += Sample::from(*coefficient) * *previous / 8192.0;
                        }
                    }
                    history.copy_within(..3, 1);
                    history[0] = *value;
                }
            }
            for (band, values) in bands
                [usize::from(channel.high_frequency_vq_start)..usize::from(channel.active_subbands)]
                .iter_mut()
                .enumerate()
            {
                let band = band + usize::from(channel.high_frequency_vq_start);
                let index =
                    usize::from(self.vq_indices[ch][band].ok_or(QuantError::MissingVectorIndex)?);
                let scale_index =
                    side.scale_indices[ch][band][0].ok_or(QuantError::MissingScale)?;
                #[allow(clippy::cast_precision_loss)] // D.1 scales are below 2^23.
                let scale = quant_tables::scale(channel.scale_codebook, scale_index)
                    .ok_or(QuantError::InvalidScale)? as Sample
                    / 16.0;
                for (out, &sample) in values[..usize::from(side.subsubframes) * 8]
                    .iter_mut()
                    .zip(vq_tables::HIGH_FREQUENCY_VQ_SAMPLES[index].iter())
                {
                    *out = Sample::from(sample) * scale;
                }
            }
        }
        // Joint bands are copied from an earlier channel after its reconstruction.
        // ETSI TS 102 114 V1.4.1, C.2.3.
        for ch in 0..count {
            if let Some(source) = header.channels[ch].joint_source {
                let source = usize::from(source);
                if source >= ch {
                    return Err(QuantError::InvalidJointSource);
                }
                let start = usize::from(header.channels[ch].active_subbands);
                let end = usize::from(header.channels[source].active_subbands);
                let (earlier, later) = output.split_at_mut(ch);
                let source_bands = &earlier[source];
                for (band, values) in later[0].iter_mut().enumerate().take(end).skip(start) {
                    let index =
                        side.joint_scale_indices[ch][band].ok_or(QuantError::MissingScale)?;
                    let scale = quant_tables::joint_scale(index).ok_or(QuantError::InvalidScale)?;
                    for (out, &sample) in values[..usize::from(side.subsubframes) * 8]
                        .iter_mut()
                        .zip(source_bands[band].iter())
                    {
                        *out = sample * scale;
                    }
                }
            }
        }
        let arrangement = header.frame.channel_arrangement;
        if header.front_sum_difference || arrangement == 3 {
            let left = match arrangement {
                1..=4 | 6 | 8 => 0,
                5 | 7 | 9 | 11 => 1,
                10 | 12 | 14 => 2,
                13 | 15 => 3,
                _ => return Err(QuantError::InvalidSumDifferenceChannels),
            };
            sum_difference_pair(output, count, left, left + 1)?;
        }
        if header.surround_sum_difference {
            let (left, right) = match arrangement {
                8 => (2, 3),
                9 | 11 => (3, 4),
                10 | 12 => (4, 5),
                13 => (5, 6),
                14 => {
                    sum_difference_pair(output, count, 4, 6)?;
                    (5, 7)
                }
                15 => (5, 7),
                _ => return Err(QuantError::InvalidSumDifferenceChannels),
            };
            sum_difference_pair(output, count, left, right)?;
        }
        Ok(())
    }

    /// Unpack the first Core subframe's coded sample indexes and validate DSYNC.
    ///
    /// # Errors
    /// Checks coded sample bounds and the DSYNC word.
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
    /// Checks coded sample bounds and the DSYNC word.
    #[allow(clippy::large_stack_arrays)] // no_std callers own fixed Core storage.
    pub fn parse(
        frame: &[u8],
        header: &CoreHeader,
        side: &SubframeSideInfo,
    ) -> Result<Self, SubframeError> {
        let mut coded = Self::empty();
        coded.parse_into(frame, header, side)?;
        Ok(coded)
    }

    /// Unpack into reusable caller-owned storage. The active channel, band,
    /// and subsubframe ranges receive current samples. Other ranges retain
    /// their earlier values. Consumers use the active ranges in the header
    /// and side information.
    ///
    /// # Errors
    /// Checks coded sample bounds and the DSYNC word.
    pub fn parse_into(
        &mut self,
        frame: &[u8],
        header: &CoreHeader,
        side: &SubframeSideInfo,
    ) -> Result<(), SubframeError> {
        if frame.len() < header.frame.frame_len {
            return Err(SubframeError::Truncated);
        }
        let frame = &frame[..header.frame.frame_len];
        let mut bits = Bits::new(frame);
        bits.set_offset(side.audio_bit_offset)
            .map_err(|_| SubframeError::Truncated)?;
        self.vq_indices.fill([None; MAX_SUBBANDS]);
        for (ch, indices) in self.vq_indices[..usize::from(header.primary_channels)]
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
        self.lfe_samples.fill(0);
        let lfe_sample_count =
            usize::from(header.lfe_interpolation) * 2 * usize::from(side.subsubframes);
        if lfe_sample_count > MAX_LFE_SAMPLES {
            return Err(SubframeError::Truncated);
        }
        for sample in &mut self.lfe_samples[..lfe_sample_count] {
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
        let mut offset = bits.offset();
        for subsubframe in 0..usize::from(side.subsubframes) {
            let sample_count =
                if subsubframe + 1 == usize::from(side.subsubframes) && side.partial_samples != 0 {
                    usize::from(side.partial_samples)
                } else {
                    8
                };
            for (ch, bands) in self.sample_indices[..usize::from(header.primary_channels)]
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
                    let indices = crate::sample::read_sample_indices_count(
                        frame,
                        &mut offset,
                        allocation,
                        selector,
                        sample_count,
                    )
                    .map_err(SubframeError::Sample)?;
                    samples[subsubframe * 8..subsubframe * 8 + sample_count]
                        .copy_from_slice(&indices[..sample_count]);
                    if sample_count != 8 {
                        samples[subsubframe * 8 + sample_count..subsubframe * 8 + 8].fill(0);
                    }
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
        self.lfe_sample_count =
            u8::try_from(lfe_sample_count).map_err(|_| SubframeError::Truncated)?;
        self.lfe_scale_index = lfe_scale_index;
        self.end_bit_offset = offset;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // Tests use exactly representable values and exact copying.
mod reconstruction_tests {
    use super::{CodedSubframe, PredictionState, sum_difference, sum_difference_pair};
    use crate::{CoreHeader, SubframeSideInfo};

    #[test]
    #[allow(clippy::large_stack_arrays)] // Fixed no_std Core workspaces.
    fn predictor_uses_previous_reconstructed_samples_and_hflag() {
        let frame = include_bytes!("../../../testdata/dts/stereo48.dts");
        let mut header = CoreHeader::parse(frame).unwrap();
        let mut side = SubframeSideInfo::parse_first(frame, &header).unwrap();
        let mut coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
        header.channels[0].scale_codebook = 6;
        side.allocation[0][0] = 1;
        side.scale_indices[0][0][0] = Some(40);
        side.predictor_modes[0][0] = true;
        side.predictor_indices[0][0] = Some(0);
        coded.sample_indices[0][0].fill(0);
        coded.sample_indices[0][0][0] = 1;
        let mut output = [[[0.0; 32]; 32]; crate::MAX_PRIMARY_CHANNELS];
        let mut history = PredictionState::new();
        coded
            .dequantize_with_history(&header, &side, &mut output, &mut history)
            .unwrap();
        let first = 6_710_886.0 / 4_194_304.0 * 200.0;
        assert!((output[0][0][0] - first).abs() < 1e-6);
        assert!((output[0][0][1] - first * 9928.0 / 8192.0).abs() < 1e-6);

        coded.sample_indices[0][0].fill(0);
        history.start_frame(true);
        coded
            .dequantize_with_history(&header, &side, &mut output, &mut history)
            .unwrap();
        assert_ne!(output[0][0][0], 0.0);
        history.start_frame(false);
        coded
            .dequantize_with_history(&header, &side, &mut output, &mut history)
            .unwrap();
        assert_eq!(output[0][0][0], 0.0);
    }

    #[test]
    #[allow(clippy::large_stack_arrays)] // Fixed no_std Core workspaces.
    fn vector_quantization_scales_published_q4_samples() {
        let frame = include_bytes!("../../../testdata/dts/stereo48.dts");
        let mut header = CoreHeader::parse(frame).unwrap();
        let mut side = SubframeSideInfo::parse_first(frame, &header).unwrap();
        let mut coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
        let band = usize::from(header.channels[0].active_subbands - 1);
        header.channels[0].high_frequency_vq_start -= 1;
        header.channels[0].scale_codebook = 6;
        side.scale_indices[0][band][0] = Some(40);
        coded.vq_indices[0][band] = Some(1);
        let mut output = [[[0.0; 32]; 32]; crate::MAX_PRIMARY_CHANNELS];
        coded.dequantize(&header, &side, &mut output).unwrap();
        assert_eq!(output[0][band][0], -50.0);
        assert_eq!(output[0][band][1], -25.0);
    }

    #[test]
    fn sum_difference_is_reversed_in_subband_samples() {
        let mut sum = [[0.0; 32]; 32];
        let mut difference = [[0.0; 32]; 32];
        sum[0][0] = 7.0;
        difference[0][0] = 3.0;
        sum_difference(&mut sum, &mut difference);
        assert_eq!(sum[0][0], 10.0);
        assert_eq!(difference[0][0], 4.0);
    }

    #[test]
    #[allow(clippy::large_stack_arrays)] // Fixed no_std Core workspace.
    fn surround_sum_difference_uses_nonadjacent_channels() {
        let mut output = [[[0.0; 32]; 32]; crate::MAX_PRIMARY_CHANNELS];
        output[4][0][0] = 7.0;
        output[6][0][0] = 3.0;
        sum_difference_pair(&mut output, 8, 4, 6).unwrap();
        assert_eq!(output[4][0][0], 10.0);
        assert_eq!(output[6][0][0], 4.0);
        assert_eq!(output[5][0][0], 0.0);
    }

    #[test]
    #[allow(clippy::large_stack_arrays)] // Fixed no_std Core workspaces.
    fn joint_band_copies_source_after_dequantization() {
        let frame = include_bytes!("../../../testdata/dts/stereo48.dts");
        let mut header = CoreHeader::parse(frame).unwrap();
        let mut side = SubframeSideInfo::parse_first(frame, &header).unwrap();
        let coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
        let band = usize::from(header.channels[0].active_subbands - 1);
        header.channels[1].active_subbands = u8::try_from(band).unwrap();
        header.channels[1].high_frequency_vq_start = u8::try_from(band).unwrap();
        header.channels[1].joint_source = Some(0);
        side.joint_scale_indices[1][band] = Some(64);
        let mut output = [[[0.0; 32]; 32]; crate::MAX_PRIMARY_CHANNELS];
        coded.dequantize(&header, &side, &mut output).unwrap();
        assert_eq!(output[1][band], output[0][band]);
    }
}
