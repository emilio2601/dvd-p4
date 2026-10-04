#![allow(unsafe_code)]

use core::arch::asm;

#[cfg(feature = "playback-profile")]
use core::cell::Cell;
#[cfg(feature = "playback-profile")]
use dvd_p4_mpeg2::{
    CodedFrameSyntax, DecodeProfileEvent, DecodeProfileStage, DecodeProfiler, PresentationInfo,
};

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
#[cfg(any(feature = "usb-test", feature = "playback-profile"))]
pub fn elapsed_since(start: u32) -> u32 {
    cycle_count().wrapping_sub(start)
}

#[cfg(feature = "playback-profile")]
const PROFILE_STAGES: [DecodeProfileStage; 33] = [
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
    DecodeProfileStage::NonIntraResidualBufferInitialize,
    DecodeProfileStage::NonIntraReaderRebase,
    DecodeProfileStage::NonIntraCodedBlockDispatch,
    DecodeProfileStage::NonIntraUncodedBlockDispatch,
    DecodeProfileStage::NonIntraResidualBlockLoop,
    DecodeProfileStage::NonIntraInverseQuantization,
    DecodeProfileStage::UnitProcess,
    DecodeProfileStage::HeaderProcess,
    DecodeProfileStage::MatrixPreparation,
    DecodeProfileStage::IntraCoefficientBlockClear,
    DecodeProfileStage::IntraDcSizeVlc,
    DecodeProfileStage::IntraDcDifferential,
    DecodeProfileStage::IntraAcVlc,
    DecodeProfileStage::IntraAcPayload,
    DecodeProfileStage::IntraCoefficientPlacement,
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
    inter_residual_density: [[Cell<u32>; 7]; 2],
    source_first: Cell<u64>,
    source_last: Cell<u64>,
    source_frames: Cell<u32>,
    predicted_intra_macroblocks: Cell<u32>,
    predicted_inter_macroblocks: Cell<u32>,
    slice_units: Cell<u32>,
    slice_bytes: Cell<u32>,
    slice_max_bytes: Cell<u32>,
    slices_over_2k: Cell<u32>,
    slices_over_4k: Cell<u32>,
    slice_first_address: Cell<u32>,
    slice_last_address: Cell<u32>,
    slices_external: Cell<u32>,
    slices_internal: Cell<u32>,
    slice_row: Cell<u16>,
    slice_parity_calls: [Cell<u32>; 2],
    slice_parity_cycles: [Cell<u64>; 2],
    picture_parity_cycles: [Cell<u64>; 2],
    peak_picture_side_cycles: Cell<u64>,
    peak_picture_imbalance_cycles: Cell<u64>,
}

#[cfg(feature = "playback-profile")]
impl Default for PlaybackProfiler {
    fn default() -> Self {
        Self {
            starts: [0; PROFILE_STAGES.len()],
            calls: core::array::from_fn(|_| Cell::new(0)),
            cycles: core::array::from_fn(|_| Cell::new(0)),
            non_intra_density: core::array::from_fn(|_| Cell::new(0)),
            inter_residual_density: core::array::from_fn(|_| {
                core::array::from_fn(|_| Cell::new(0))
            }),
            source_first: Cell::new(0),
            source_last: Cell::new(0),
            source_frames: Cell::new(0),
            predicted_intra_macroblocks: Cell::new(0),
            predicted_inter_macroblocks: Cell::new(0),
            slice_units: Cell::new(0),
            slice_bytes: Cell::new(0),
            slice_max_bytes: Cell::new(0),
            slices_over_2k: Cell::new(0),
            slices_over_4k: Cell::new(0),
            slice_first_address: Cell::new(0),
            slice_last_address: Cell::new(0),
            slices_external: Cell::new(0),
            slices_internal: Cell::new(0),
            slice_row: Cell::new(0),
            slice_parity_calls: core::array::from_fn(|_| Cell::new(0)),
            slice_parity_cycles: core::array::from_fn(|_| Cell::new(0)),
            picture_parity_cycles: core::array::from_fn(|_| Cell::new(0)),
            peak_picture_side_cycles: Cell::new(0),
            peak_picture_imbalance_cycles: Cell::new(0),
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

    pub fn drain_inter_residual_density(&self) -> [[u32; 7]; 2] {
        core::array::from_fn(|layout| {
            core::array::from_fn(|count| self.inter_residual_density[layout][count].replace(0))
        })
    }

    pub fn drain_source_range(&self) -> (u64, u64, u32) {
        (
            self.source_first.get(),
            self.source_last.get(),
            self.source_frames.replace(0),
        )
    }

    pub fn drain_slice_balance(&self) -> (u32, u32, u64, u64, u64, u64) {
        (
            self.slice_parity_calls[0].replace(0),
            self.slice_parity_calls[1].replace(0),
            self.slice_parity_cycles[0].replace(0),
            self.slice_parity_cycles[1].replace(0),
            self.peak_picture_side_cycles.replace(0),
            self.peak_picture_imbalance_cycles.replace(0),
        )
    }

    pub fn drain_predicted_macroblock_counts(&self) -> (u32, u32) {
        (
            self.predicted_intra_macroblocks.replace(0),
            self.predicted_inter_macroblocks.replace(0),
        )
    }

    pub fn drain_slice_lengths(&self) -> (u32, u32, u32, u32, u32, u32, u32, u32, u32) {
        (
            self.slice_units.replace(0),
            self.slice_bytes.replace(0),
            self.slice_max_bytes.replace(0),
            self.slices_over_2k.replace(0),
            self.slices_over_4k.replace(0),
            self.slice_first_address.replace(0),
            self.slice_last_address.replace(0),
            self.slices_external.replace(0),
            self.slices_internal.replace(0),
        )
    }
}

#[cfg(feature = "playback-profile")]
impl DecodeProfiler for PlaybackProfiler {
    fn frame_completed(&mut self, syntax: &CodedFrameSyntax, _presentation: PresentationInfo) {
        let offset = syntax.first_picture().source_range.start;
        if self.source_frames.get() == 0 {
            self.source_first.set(offset);
        }
        self.source_last.set(offset);
        self.source_frames
            .set(self.source_frames.get().saturating_add(1));
        let even = self.picture_parity_cycles[0].replace(0);
        let odd = self.picture_parity_cycles[1].replace(0);
        self.peak_picture_side_cycles
            .set(self.peak_picture_side_cycles.get().max(even.max(odd)));
        self.peak_picture_imbalance_cycles.set(
            self.peak_picture_imbalance_cycles
                .get()
                .max(even.abs_diff(odd)),
        );
    }

    fn slice_row(&mut self, macroblock_row: u16) {
        self.slice_row.set(macroblock_row);
    }

    #[inline(always)]
    fn begin(&mut self, stage: DecodeProfileStage) {
        if let Some(index) = profile_stage_index(stage) {
            self.starts[index] = cycle_count();
        }
    }

    #[inline(always)]
    fn end(&mut self, stage: DecodeProfileStage) {
        if let Some(index) = profile_stage_index(stage) {
            let elapsed = elapsed_since(self.starts[index]);
            self.calls[index].set(self.calls[index].get().wrapping_add(1));
            self.cycles[index].set(self.cycles[index].get().wrapping_add(elapsed));
            if matches!(
                stage,
                DecodeProfileStage::IntraSliceDecode | DecodeProfileStage::PredictedSliceDecode
            ) {
                let parity = usize::from(self.slice_row.get() & 1);
                self.slice_parity_calls[parity]
                    .set(self.slice_parity_calls[parity].get().wrapping_add(1));
                self.slice_parity_cycles[parity]
                    .set(self.slice_parity_cycles[parity].get() + u64::from(elapsed));
                self.picture_parity_cycles[parity]
                    .set(self.picture_parity_cycles[parity].get() + u64::from(elapsed));
            }
        }
    }

    #[inline(always)]
    fn non_intra_block_density(&mut self, non_zero_count: u8) {
        let counter = &self.non_intra_density[usize::from(non_zero_count)];
        counter.set(counter.get().wrapping_add(1));
    }

    fn event(&mut self, event: DecodeProfileEvent) {
        match event {
            DecodeProfileEvent::PredictedIntraMacroblock => self
                .predicted_intra_macroblocks
                .set(self.predicted_intra_macroblocks.get().wrapping_add(1)),
            DecodeProfileEvent::PredictedInterMacroblock => self
                .predicted_inter_macroblocks
                .set(self.predicted_inter_macroblocks.get().wrapping_add(1)),
            _ => {}
        }
    }

    fn slice_payload(&mut self, payload: &[u8]) {
        let bytes = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let address = u32::try_from(payload.as_ptr() as usize).unwrap_or(u32::MAX);
        if self.slice_units.get() == 0 {
            self.slice_first_address.set(address);
        }
        self.slice_last_address.set(address);
        if address >= esp_idf_svc::sys::SOC_EXTRAM_LOW
            && address < esp_idf_svc::sys::SOC_EXTRAM_HIGH
        {
            self.slices_external
                .set(self.slices_external.get().wrapping_add(1));
        }
        if address >= esp_idf_svc::sys::SOC_DRAM_LOW && address < esp_idf_svc::sys::SOC_DRAM_HIGH {
            self.slices_internal
                .set(self.slices_internal.get().wrapping_add(1));
        }
        self.slice_units.set(self.slice_units.get().wrapping_add(1));
        self.slice_bytes
            .set(self.slice_bytes.get().wrapping_add(bytes));
        self.slice_max_bytes
            .set(self.slice_max_bytes.get().max(bytes));
        if bytes > 2048 {
            self.slices_over_2k
                .set(self.slices_over_2k.get().wrapping_add(1));
        }
        if bytes > 4096 {
            self.slices_over_4k
                .set(self.slices_over_4k.get().wrapping_add(1));
        }
    }

    #[inline(always)]
    fn inter_macroblock_residual_density(&mut self, coded_blocks: u8, field_dct: bool) {
        let counter =
            &self.inter_residual_density[usize::from(field_dct)][usize::from(coded_blocks)];
        counter.set(counter.get().wrapping_add(1));
    }
}

#[cfg(feature = "playback-profile")]
fn profile_stage_index(stage: DecodeProfileStage) -> Option<usize> {
    Some(match stage {
        DecodeProfileStage::IntraSliceDecode => 0,
        DecodeProfileStage::IntraCoefficientDecode => 1,
        DecodeProfileStage::InverseQuantization => 2,
        DecodeProfileStage::InverseDct => 3,
        DecodeProfileStage::IntraSamplePlacement => 4,
        DecodeProfileStage::PredictedSliceDecode => 5,
        DecodeProfileStage::PredictedMacroblockModeDecode => 6,
        DecodeProfileStage::CodedBlockPatternDecode => 7,
        DecodeProfileStage::MotionVectorDecode => 8,
        DecodeProfileStage::NonIntraResidualDecode => 9,
        DecodeProfileStage::NonIntraCoefficientDecode => 10,
        DecodeProfileStage::NonIntraInverseDct => 11,
        DecodeProfileStage::InterReconstruction => 12,
        DecodeProfileStage::InterPredictionPlanning => 13,
        DecodeProfileStage::InterPredictionKernel => 14,
        DecodeProfileStage::InterResidualAddition => 15,
        DecodeProfileStage::PredictedSliceTerminationCheck => 16,
        DecodeProfileStage::MacroblockAddressIncrementDecode => 17,
        DecodeProfileStage::NonIntraResidualBufferInitialize => 18,
        DecodeProfileStage::NonIntraReaderRebase => 19,
        DecodeProfileStage::NonIntraCodedBlockDispatch => 20,
        DecodeProfileStage::NonIntraUncodedBlockDispatch => 21,
        DecodeProfileStage::NonIntraResidualBlockLoop => 22,
        DecodeProfileStage::NonIntraInverseQuantization => 23,
        DecodeProfileStage::UnitProcess => 24,
        DecodeProfileStage::HeaderProcess => 25,
        DecodeProfileStage::MatrixPreparation => 26,
        DecodeProfileStage::IntraCoefficientBlockClear => 27,
        DecodeProfileStage::IntraDcSizeVlc => 28,
        DecodeProfileStage::IntraDcDifferential => 29,
        DecodeProfileStage::IntraAcVlc => 30,
        DecodeProfileStage::IntraAcPayload => 31,
        DecodeProfileStage::IntraCoefficientPlacement => 32,
        _ => return None,
    })
}
