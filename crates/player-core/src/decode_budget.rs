//! Bounded coded-picture work measurements against each frame's duration.

/// Number of coded frames in one report.
pub const WINDOW_FRAMES: usize = 300;

/// Coding type of one complete frame or field pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PictureKind {
    I,
    P,
    B,
}

/// Picture-work summary for one window of coded frames.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecodeBudgetSummary {
    pub frames: u32,
    pub frames_i: u32,
    pub frames_p: u32,
    pub frames_b: u32,
    pub over_budget: u32,
    pub over_i: u32,
    pub over_p: u32,
    pub over_b: u32,
    pub total_work_us: u64,
    pub total_budget_us: u64,
    pub total_excess_us: u64,
    pub median_work_us: u32,
    pub p95_work_us: u32,
    pub median_excess_us: u32,
    pub p95_excess_us: u32,
    pub max_excess_us: u32,
    pub max_excess_i_us: u32,
    pub max_excess_p_us: u32,
    pub max_excess_b_us: u32,
    pub max_work_us: u32,
    pub max_work_source_offset: u64,
    pub max_work_kind: Option<PictureKind>,
    pub first_source_offset: u64,
    pub last_source_offset: u64,
    pub worst_source_offset: u64,
    pub worst_kind: Option<PictureKind>,
}

/// Timed picture setup and slice reconstruction before output reordering.
pub struct DecodeBudgetWindow {
    frames: u32,
    frames_i: u32,
    frames_p: u32,
    frames_b: u32,
    over_budget: u32,
    over_i: u32,
    over_p: u32,
    over_b: u32,
    total_work_ns: u64,
    total_budget_ns: u64,
    total_excess_ns: u64,
    max_excess_ns: u64,
    max_excess_by_kind_ns: [u64; 3],
    max_work_ns: u64,
    max_work_source_offset: u64,
    max_work_kind: Option<PictureKind>,
    first_source_offset: u64,
    last_source_offset: u64,
    worst_source_offset: u64,
    worst_kind: Option<PictureKind>,
    excess_us: [u32; WINDOW_FRAMES],
    work_us: [u32; WINDOW_FRAMES],
}

impl Default for DecodeBudgetWindow {
    fn default() -> Self {
        Self {
            frames: 0,
            frames_i: 0,
            frames_p: 0,
            frames_b: 0,
            over_budget: 0,
            over_i: 0,
            over_p: 0,
            over_b: 0,
            total_work_ns: 0,
            total_budget_ns: 0,
            total_excess_ns: 0,
            max_excess_ns: 0,
            max_excess_by_kind_ns: [0; 3],
            max_work_ns: 0,
            max_work_source_offset: 0,
            max_work_kind: None,
            first_source_offset: 0,
            last_source_offset: 0,
            worst_source_offset: 0,
            worst_kind: None,
            excess_us: [0; WINDOW_FRAMES],
            work_us: [0; WINDOW_FRAMES],
        }
    }
}

impl DecodeBudgetWindow {
    /// Records picture work and presentation duration before reordering.
    /// Returns a summary when the 300-frame window is complete.
    pub fn record(
        &mut self,
        work_ns: u64,
        budget_ns: u64,
        source_offset: u64,
        kind: PictureKind,
    ) -> Option<DecodeBudgetSummary> {
        let excess_ns = work_ns.saturating_sub(budget_ns);
        if excess_ns != 0 {
            self.excess_us[self.over_budget as usize] =
                u32::try_from(excess_ns.div_ceil(1_000)).unwrap_or(u32::MAX);
            self.over_budget += 1;
            match kind {
                PictureKind::I => self.over_i += 1,
                PictureKind::P => self.over_p += 1,
                PictureKind::B => self.over_b += 1,
            }
            let kind_index = match kind {
                PictureKind::I => 0,
                PictureKind::P => 1,
                PictureKind::B => 2,
            };
            self.max_excess_by_kind_ns[kind_index] =
                self.max_excess_by_kind_ns[kind_index].max(excess_ns);
            if excess_ns > self.max_excess_ns {
                self.max_excess_ns = excess_ns;
                self.worst_source_offset = source_offset;
                self.worst_kind = Some(kind);
            }
        }
        if self.frames == 0 {
            self.first_source_offset = source_offset;
        }
        self.last_source_offset = source_offset;
        self.work_us[self.frames as usize] =
            u32::try_from(work_ns.div_ceil(1_000)).unwrap_or(u32::MAX);
        self.frames += 1;
        match kind {
            PictureKind::I => self.frames_i += 1,
            PictureKind::P => self.frames_p += 1,
            PictureKind::B => self.frames_b += 1,
        }
        self.total_work_ns = self.total_work_ns.saturating_add(work_ns);
        self.total_budget_ns = self.total_budget_ns.saturating_add(budget_ns);
        self.total_excess_ns = self.total_excess_ns.saturating_add(excess_ns);
        if work_ns > self.max_work_ns {
            self.max_work_ns = work_ns;
            self.max_work_source_offset = source_offset;
            self.max_work_kind = Some(kind);
        }
        if self.frames as usize == WINDOW_FRAMES {
            let summary = self.summary();
            *self = Self::default();
            Some(summary)
        } else {
            None
        }
    }

    /// Returns the current partial window, if it has any output frames.
    pub fn finish(&mut self) -> Option<DecodeBudgetSummary> {
        if self.frames == 0 {
            return None;
        }
        let summary = self.summary();
        *self = Self::default();
        Some(summary)
    }

    fn summary(&mut self) -> DecodeBudgetSummary {
        let over = self.over_budget as usize;
        self.excess_us[..over].sort_unstable();
        let count = self.frames as usize;
        self.work_us[..count].sort_unstable();
        DecodeBudgetSummary {
            frames: self.frames,
            frames_i: self.frames_i,
            frames_p: self.frames_p,
            frames_b: self.frames_b,
            over_budget: self.over_budget,
            over_i: self.over_i,
            over_p: self.over_p,
            over_b: self.over_b,
            total_work_us: self.total_work_ns / 1_000,
            total_budget_us: self.total_budget_ns / 1_000,
            total_excess_us: self.total_excess_ns / 1_000,
            median_work_us: self.work_us[count / 2],
            p95_work_us: self.work_us[(count * 95).div_ceil(100) - 1],
            median_excess_us: if over == 0 {
                0
            } else {
                self.excess_us[over / 2]
            },
            p95_excess_us: if over == 0 {
                0
            } else {
                self.excess_us[(over * 95).div_ceil(100) - 1]
            },
            max_excess_us: u32::try_from(self.max_excess_ns.div_ceil(1_000)).unwrap_or(u32::MAX),
            max_excess_i_us: u32::try_from(self.max_excess_by_kind_ns[0].div_ceil(1_000))
                .unwrap_or(u32::MAX),
            max_excess_p_us: u32::try_from(self.max_excess_by_kind_ns[1].div_ceil(1_000))
                .unwrap_or(u32::MAX),
            max_excess_b_us: u32::try_from(self.max_excess_by_kind_ns[2].div_ceil(1_000))
                .unwrap_or(u32::MAX),
            max_work_us: u32::try_from(self.max_work_ns.div_ceil(1_000)).unwrap_or(u32::MAX),
            max_work_source_offset: self.max_work_source_offset,
            max_work_kind: self.max_work_kind,
            first_source_offset: self.first_source_offset,
            last_source_offset: self.last_source_offset,
            worst_source_offset: self.worst_source_offset,
            worst_kind: self.worst_kind,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DecodeBudgetWindow, PictureKind, WINDOW_FRAMES};

    #[test]
    fn counts_only_work_above_the_exact_duration() {
        let mut window = DecodeBudgetWindow::default();
        window.record(33_366_666, 33_366_667, 1, PictureKind::I);
        window.record(33_366_667, 33_366_667, 2, PictureKind::P);
        window.record(34_366_667, 33_366_667, 3, PictureKind::B);
        window.record(35_366_667, 33_366_667, 4, PictureKind::P);
        let summary = window.finish().unwrap();
        assert_eq!(summary.frames, 4);
        assert_eq!(
            (summary.frames_i, summary.frames_p, summary.frames_b),
            (1, 2, 1)
        );
        assert_eq!(summary.over_budget, 2);
        assert_eq!((summary.over_i, summary.over_p, summary.over_b), (0, 1, 1));
        assert_eq!(summary.total_excess_us, 3_000);
        assert_eq!(summary.total_budget_us, 133_466);
        assert_eq!(summary.median_work_us, 34_367);
        assert_eq!(summary.p95_work_us, 35_367);
        assert_eq!(summary.median_excess_us, 2_000);
        assert_eq!(summary.p95_excess_us, 2_000);
        assert_eq!(summary.max_excess_us, 2_000);
        assert_eq!(
            (
                summary.max_excess_i_us,
                summary.max_excess_p_us,
                summary.max_excess_b_us,
            ),
            (0, 2_000, 1_000)
        );
        assert_eq!(summary.max_work_source_offset, 4);
        assert_eq!(summary.max_work_kind, Some(PictureKind::P));
        assert_eq!(
            (summary.first_source_offset, summary.last_source_offset),
            (1, 4)
        );
        assert_eq!(summary.worst_source_offset, 4);
        assert_eq!(summary.worst_kind, Some(PictureKind::P));
        assert!(window.finish().is_none());
    }

    #[test]
    fn full_window_resets_without_losing_the_last_sample() {
        let mut window = DecodeBudgetWindow::default();
        for index in 0..WINDOW_FRAMES {
            let summary = window.record(2_000, 1_000, index as u64, PictureKind::I);
            if index + 1 == WINDOW_FRAMES {
                assert_eq!(
                    summary.unwrap().over_budget,
                    u32::try_from(WINDOW_FRAMES).unwrap()
                );
            } else {
                assert!(summary.is_none());
            }
        }
        assert!(window.finish().is_none());
    }
}
