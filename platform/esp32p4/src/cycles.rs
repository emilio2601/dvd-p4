#![allow(unsafe_code)]

use core::arch::asm;

#[cfg(feature = "playback-profile")]
use core::cell::Cell;
#[cfg(feature = "playback-profile")]
use dvd_p4_mpeg2::{DecodeProfileStage, DecodeProfiler};

#[inline(always)]
pub fn cycle_count() -> u32 {
    let count;
    // SAFETY: `rdcycle` reads the calling core's architectural cycle counter
    // and has no operands other than the output register. Omitting `nomem`
    // prevents measured memory operations from crossing this boundary.
    unsafe {
        asm!("rdcycle {count}", count = out(reg) count, options(nostack));
    }
    count
}

#[inline(always)]
pub fn elapsed_since(start: u32) -> u32 {
    cycle_count().wrapping_sub(start)
}

#[cfg(feature = "playback-profile")]
const PROFILE_STAGES: [DecodeProfileStage; 18] = [
    DecodeProfileStage::IntraSliceDecode,
    DecodeProfileStage::IntraCoefficientDecode,
    DecodeProfileStage::InverseQuantization,
    DecodeProfileStage::InverseDct,
    DecodeProfileStage::IntraSamplePlacement,
    DecodeProfileStage::PredictedSliceDecode,
    DecodeProfileStage::PredictedMacroblockModeDecode,
    DecodeProfileStage::CodedBlockPatternDecode,
    DecodeProfileStage::MotionVectorDecode,
    DecodeProfileStage::NonIntraResidualDecode,
    DecodeProfileStage::NonIntraCoefficientDecode,
    DecodeProfileStage::NonIntraInverseDct,
    DecodeProfileStage::InterReconstruction,
    DecodeProfileStage::InterPredictionPlanning,
    DecodeProfileStage::InterPredictionKernel,
    DecodeProfileStage::InterResidualAddition,
    DecodeProfileStage::PredictedSliceTerminationCheck,
    DecodeProfileStage::MacroblockAddressIncrementDecode,
];

#[cfg(feature = "playback-profile")]
#[derive(Clone, Copy, Debug, Default)]
pub struct StageCounter {
    pub calls: u32,
    pub cycles: u32,
}

/// Lightweight selected-stage profiler for integrated playback attribution.
///
/// Counters are drained every 30 decoded frames, well inside the 32-bit cycle
/// counter's wrap interval at the configured 400 MHz CPU frequency.
#[cfg(feature = "playback-profile")]
pub struct PlaybackProfiler {
    starts: [u32; PROFILE_STAGES.len()],
    calls: [Cell<u32>; PROFILE_STAGES.len()],
    cycles: [Cell<u32>; PROFILE_STAGES.len()],
    non_intra_density: [Cell<u32>; 65],
}

#[cfg(feature = "playback-profile")]
impl Default for PlaybackProfiler {
    fn default() -> Self {
        Self {
            starts: [0; PROFILE_STAGES.len()],
            calls: core::array::from_fn(|_| Cell::new(0)),
            cycles: core::array::from_fn(|_| Cell::new(0)),
            non_intra_density: core::array::from_fn(|_| Cell::new(0)),
        }
    }
}

#[cfg(feature = "playback-profile")]
impl PlaybackProfiler {
    pub fn drain(&self) -> [StageCounter; PROFILE_STAGES.len()] {
        core::array::from_fn(|index| StageCounter {
            calls: self.calls[index].replace(0),
            cycles: self.cycles[index].replace(0),
        })
    }

    pub fn drain_non_intra_density(&self) -> [u32; 65] {
        core::array::from_fn(|index| self.non_intra_density[index].replace(0))
    }
}

#[cfg(feature = "playback-profile")]
impl DecodeProfiler for PlaybackProfiler {
    #[inline(always)]
    fn begin(&mut self, stage: DecodeProfileStage) {
        if let Some(index) = profile_stage_index(stage) {
            self.starts[index] = cycle_count();
        }
    }

    #[inline(always)]
    fn end(&mut self, stage: DecodeProfileStage) {
        if let Some(index) = profile_stage_index(stage) {
            self.calls[index].set(self.calls[index].get().wrapping_add(1));
            self.cycles[index].set(
                self.cycles[index]
                    .get()
                    .wrapping_add(elapsed_since(self.starts[index])),
            );
        }
    }

    #[inline(always)]
    fn non_intra_block_density(&mut self, non_zero_count: u8) {
        let counter = &self.non_intra_density[usize::from(non_zero_count)];
        counter.set(counter.get().wrapping_add(1));
    }
}

#[cfg(feature = "playback-profile")]
fn profile_stage_index(stage: DecodeProfileStage) -> Option<usize> {
    PROFILE_STAGES
        .iter()
        .position(|candidate| *candidate == stage)
}
