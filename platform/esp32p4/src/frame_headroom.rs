//! Coded-picture span and active decoder-call time.

use dvd_p4_mpeg2::{
    CodedFrameKind, CodedFrameSyntax, DecodeProfileStage, DecodeProfiler, PresentationInfo,
};

const CPU_MHZ: u32 = esp_idf_svc::sys::CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ;
const CPU_HZ: u64 = CPU_MHZ as u64 * 1_000_000;

/// One decoder task owns this collector. Only picture and decoder-call
/// boundaries read the cycle counter.
pub struct FrameHeadroomProfiler {
    picture_started: bool,
    call_active: bool,
    span_start_cycles: u32,
    call_start_cycles: u32,
    step_start_cycles: u32,
    work_cycles: u64,
    total_work_cycles: u64,
    total_step_cycles: u64,
    frames: u32,
    span_over: [u32; 3],
    work_over: [u32; 3],
    span_max_excess_cycles: [u32; 3],
    work_max_excess_cycles: [u32; 3],
    min_span_head_cycles: i32,
    min_work_head_cycles: i32,
    worst_work_source: u64,
}

impl Default for FrameHeadroomProfiler {
    fn default() -> Self {
        Self {
            picture_started: false,
            call_active: false,
            span_start_cycles: 0,
            call_start_cycles: 0,
            step_start_cycles: 0,
            work_cycles: 0,
            total_work_cycles: 0,
            total_step_cycles: 0,
            frames: 0,
            span_over: [0; 3],
            work_over: [0; 3],
            span_max_excess_cycles: [0; 3],
            work_max_excess_cycles: [0; 3],
            min_span_head_cycles: i32::MAX,
            min_work_head_cycles: i32::MAX,
            worst_work_source: 0,
        }
    }
}

impl FrameHeadroomProfiler {
    pub fn decode_call_started(&mut self) {
        let now = crate::cycles::cycle_count();
        self.call_active = true;
        self.step_start_cycles = now;
        if self.picture_started {
            self.call_start_cycles = now;
        }
    }

    pub fn decode_call_ended(&mut self) {
        let now = crate::cycles::cycle_count();
        self.total_step_cycles += u64::from(now.wrapping_sub(self.step_start_cycles));
        if self.picture_started && self.call_active {
            self.work_cycles += u64::from(now.wrapping_sub(self.call_start_cycles));
        }
        self.call_active = false;
    }

    /// Drains one 300-picture report without changing an active picture.
    pub fn drain(&mut self) -> Summary {
        let span_min = std::mem::replace(&mut self.min_span_head_cycles, i32::MAX);
        let work_min = std::mem::replace(&mut self.min_work_head_cycles, i32::MAX);
        Summary {
            frames: std::mem::take(&mut self.frames),
            total_work_us: std::mem::take(&mut self.total_work_cycles) / u64::from(CPU_MHZ),
            total_step_us: std::mem::take(&mut self.total_step_cycles) / u64::from(CPU_MHZ),
            span_over: std::mem::take(&mut self.span_over),
            work_over: std::mem::take(&mut self.work_over),
            span_max_excess_us: std::mem::take(&mut self.span_max_excess_cycles)
                .map(|cycles| cycles.div_ceil(CPU_MHZ)),
            work_max_excess_us: std::mem::take(&mut self.work_max_excess_cycles)
                .map(|cycles| cycles.div_ceil(CPU_MHZ)),
            min_span_head_us: head_us(span_min),
            min_work_head_us: head_us(work_min),
            min_span_head_cycles: if span_min == i32::MAX { 0 } else { span_min },
            worst_work_source: std::mem::take(&mut self.worst_work_source),
        }
    }
}

impl DecodeProfiler for FrameHeadroomProfiler {
    #[inline(always)]
    fn picture_started(&mut self) {
        let now = crate::cycles::cycle_count();
        self.span_start_cycles = now;
        self.call_start_cycles = now;
        self.work_cycles = 0;
        self.picture_started = true;
    }

    #[inline(always)]
    fn begin(&mut self, _stage: DecodeProfileStage) {}

    #[inline(always)]
    fn end(&mut self, _stage: DecodeProfileStage) {}

    fn frame_completed(&mut self, syntax: &CodedFrameSyntax, presentation: PresentationInfo) {
        if !self.picture_started {
            return;
        }
        let now = crate::cycles::cycle_count();
        let span_cycles = u64::from(now.wrapping_sub(self.span_start_cycles));
        let work_cycles = self.work_cycles
            + if self.call_active {
                u64::from(now.wrapping_sub(self.call_start_cycles))
            } else {
                0
            };
        self.total_work_cycles += work_cycles;
        let duration = presentation.duration;
        let budget_cycles =
            u64::from(duration.numerator) * CPU_HZ / u64::from(duration.denominator);
        let kind = match syntax.kind().expect("validated coded frame") {
            CodedFrameKind::I => 0,
            CodedFrameKind::P => 1,
            CodedFrameKind::B => 2,
        };
        self.frames += 1;
        record_head(
            budget_cycles,
            span_cycles,
            kind,
            &mut self.span_over,
            &mut self.span_max_excess_cycles,
            &mut self.min_span_head_cycles,
        );
        let previous_work_head = self.min_work_head_cycles;
        record_head(
            budget_cycles,
            work_cycles,
            kind,
            &mut self.work_over,
            &mut self.work_max_excess_cycles,
            &mut self.min_work_head_cycles,
        );
        if self.min_work_head_cycles < previous_work_head {
            self.worst_work_source = syntax.first_picture().source_range.start;
        }
        self.picture_started = false;
    }

    fn stream_reset(&mut self) {
        self.picture_started = false;
        self.work_cycles = 0;
    }
}

fn record_head(
    budget_cycles: u64,
    elapsed_cycles: u64,
    kind: usize,
    over: &mut [u32; 3],
    max_excess_cycles: &mut [u32; 3],
    min_head_cycles: &mut i32,
) {
    let head = (budget_cycles as i64 - elapsed_cycles as i64)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    *min_head_cycles = (*min_head_cycles).min(head);
    if head < 0 {
        over[kind] += 1;
        max_excess_cycles[kind] = max_excess_cycles[kind].max(head.unsigned_abs());
    }
}

fn head_us(head_cycles: i32) -> i32 {
    if head_cycles == i32::MAX {
        0
    } else {
        head_cycles.div_euclid(CPU_MHZ as i32)
    }
}

pub struct Summary {
    pub frames: u32,
    pub total_work_us: u64,
    pub total_step_us: u64,
    pub span_over: [u32; 3],
    pub work_over: [u32; 3],
    pub span_max_excess_us: [u32; 3],
    pub work_max_excess_us: [u32; 3],
    pub min_span_head_us: i32,
    pub min_work_head_us: i32,
    pub min_span_head_cycles: i32,
    pub worst_work_source: u64,
}
