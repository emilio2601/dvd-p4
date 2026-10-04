//! Optional picture setup and slice timing before presentation reordering.

use std::time::Instant;

use dvd_p4_mpeg2::{
    CodedFrameKind, CodedFrameSyntax, DecodeProfileStage, DecodeProfiler, PresentationInfo,
};
use dvd_p4_player_core::decode_budget::{DecodeBudgetSummary, DecodeBudgetWindow, PictureKind};

#[derive(Default)]
pub struct FrameBudgetProfiler {
    started: Option<Instant>,
    picture_work_ns: u64,
    total_frames: u64,
    window: DecodeBudgetWindow,
}

impl FrameBudgetProfiler {
    pub fn finish(&mut self) {
        if let Some(summary) = self.window.finish() {
            log_summary(summary, self.total_frames);
        }
    }
}

impl DecodeProfiler for FrameBudgetProfiler {
    #[inline(always)]
    fn begin(&mut self, stage: DecodeProfileStage) {
        if stage == DecodeProfileStage::PictureWork {
            self.started = Some(Instant::now());
        }
    }

    #[inline(always)]
    fn end(&mut self, stage: DecodeProfileStage) {
        if stage == DecodeProfileStage::PictureWork {
            if let Some(started) = self.started.take() {
                self.picture_work_ns = self.picture_work_ns.saturating_add(
                    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                );
            }
        }
    }

    fn frame_completed(&mut self, syntax: &CodedFrameSyntax, presentation: PresentationInfo) {
        let duration = presentation.duration;
        let budget_ns = u64::try_from(
            u128::from(duration.numerator) * 1_000_000_000 / u128::from(duration.denominator),
        )
        .unwrap_or(u64::MAX);
        let kind = match syntax.kind().expect("validated coded frame") {
            CodedFrameKind::I => PictureKind::I,
            CodedFrameKind::P => PictureKind::P,
            CodedFrameKind::B => PictureKind::B,
        };
        self.total_frames += 1;
        if let Some(summary) = self.window.record(
            std::mem::take(&mut self.picture_work_ns),
            budget_ns,
            syntax.first_picture().source_range.start,
            kind,
        ) {
            log_summary(summary, self.total_frames);
        }
    }

    fn stream_reset(&mut self) {
        self.started = None;
        self.picture_work_ns = 0;
        self.finish();
    }
}

fn log_summary(summary: DecodeBudgetSummary, total_frames: u64) {
    log::info!(
        "playback_picture_budget end={} frames={} i={} p={} b={} \
         over={} over_i={} over_p={} over_b={} \
         work_us={} budget_us={} excess_us={} \
         work_p50_us={} work_p95_us={} work_max_us={} \
         excess_max_i_us={} excess_max_p_us={} excess_max_b_us={} \
         worst_offset={} worst_kind={:?}",
        total_frames,
        summary.frames,
        summary.frames_i,
        summary.frames_p,
        summary.frames_b,
        summary.over_budget,
        summary.over_i,
        summary.over_p,
        summary.over_b,
        summary.total_work_us,
        summary.total_budget_us,
        summary.total_excess_us,
        summary.median_work_us,
        summary.p95_work_us,
        summary.max_work_us,
        summary.max_excess_i_us,
        summary.max_excess_p_us,
        summary.max_excess_b_us,
        summary.worst_source_offset,
        summary.worst_kind,
    );
}
