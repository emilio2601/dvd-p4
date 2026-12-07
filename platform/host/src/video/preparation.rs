//! Two disposable future pictures. This does not queue display submissions.
use dvd_p4_player_core::presentation::VideoFrame;
use std::time::Duration;

pub(super) const PHASES: u8 = 6;

#[derive(Default)]
pub(super) struct Plan {
    frames: [Option<VideoFrame>; 2],
    phases: [u8; 2],
}

impl Plan {
    pub fn has_ready(&self) -> bool {
        self.phases.contains(&PHASES)
    }

    pub fn ready(&self, frame: VideoFrame) -> bool {
        self.frames
            .iter()
            .position(|f| *f == Some(frame))
            .is_some_and(|i| self.phases[i] == PHASES)
    }

    pub fn phase(&self, frame: VideoFrame) -> u8 {
        self.frames
            .iter()
            .position(|f| *f == Some(frame))
            .map_or(0, |i| self.phases[i])
    }

    pub fn slot(&mut self, frame: VideoFrame) -> usize {
        if let Some(i) = self.frames.iter().position(|f| *f == Some(frame)) {
            return i;
        }
        // Foreground presentation can replace obsolete preparation immediately.
        let i = self.frames.iter().position(Option::is_none).unwrap_or(0);
        self.frames[i] = Some(frame);
        self.phases[i] = 0;
        i
    }

    pub fn finish_phase(&mut self, slot: usize) {
        self.phases[slot] += 1;
    }

    pub fn consume(&mut self, frame: VideoFrame) -> usize {
        let i = self
            .frames
            .iter()
            .position(|f| *f == Some(frame))
            .expect("prepared picture");
        assert_eq!(self.phases[i], PHASES);
        self.frames[i] = None;
        self.phases[i] = 0;
        i
    }

    pub fn retain(&mut self, wanted: &[Option<VideoFrame>]) {
        for i in 0..2 {
            if self.frames[i].is_some_and(|f| !wanted.contains(&Some(f))) {
                self.frames[i] = None;
                self.phases[i] = 0;
            }
        }
    }
}

/// A recent peak decays slowly. A long call reserves more room on later turns.
pub(super) struct Estimate(Duration);

impl Estimate {
    pub const fn new(initial: Duration) -> Self {
        Self(initial)
    }
    pub fn duration(&self) -> Duration {
        self.0
    }
    pub fn observe(&mut self, elapsed: Duration) {
        self.0 = elapsed.max(self.0.mul_f64(0.98));
    }
}

pub(super) fn fits(remaining: Duration, upload: Duration, draw: Duration) -> bool {
    remaining
        >= upload
            .saturating_add(draw)
            .saturating_add(Duration::from_micros(500))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(epoch: u32, pts: u64) -> VideoFrame {
        VideoFrame {
            epoch,
            pts_90khz: pts,
            duration_90khz: 3003,
            picture_flags: 0,
            data_len: 6,
        }
    }
    fn ready(p: &mut Plan, f: VideoFrame) -> usize {
        let i = p.slot(f);
        for _ in 0..PHASES {
            p.finish_phase(i);
        }
        i
    }
    #[test]
    fn consuming_front_preserves_second_and_recycles_only_the_front_slot() {
        let mut p = Plan::default();
        let a = frame(1, 0);
        let b = frame(1, 3003);
        let c = frame(1, 6006);
        let ai = ready(&mut p, a);
        let bi = ready(&mut p, b);
        assert_ne!(ai, bi);
        assert_eq!(p.consume(a), ai);
        assert!(p.ready(b));
        p.retain(&[Some(b), Some(c)]);
        assert_eq!(p.slot(c), ai);
        assert!(p.ready(b));
    }
    #[test]
    fn seek_and_dropped_front_discard_preparation_without_draining_it() {
        let mut p = Plan::default();
        let a = frame(1, 0);
        let b = frame(1, 3003);
        ready(&mut p, a);
        let bi = p.slot(b);
        p.finish_phase(bi);
        p.retain(&[Some(b)]);
        assert!(!p.ready(a));
        assert_eq!(p.phase(b), 1);
        let seek = frame(2, 3003);
        p.retain(&[Some(seek)]);
        assert_eq!(p.phase(seek), 0);
        assert!(!p.ready(b));
        ready(&mut p, seek);
        assert!(p.ready(seek));
    }
    #[test]
    fn admission_reserves_upload_draw_and_dispatch_margin() {
        let ms = Duration::from_millis;
        assert!(!fits(ms(10), ms(8), ms(3)));
        assert!(!fits(Duration::ZERO, ms(1), ms(1)));
        assert!(fits(ms(12), ms(8), ms(3)));
        let mut e = Estimate::new(ms(3));
        e.observe(ms(8));
        assert_eq!(e.duration(), ms(8));
        e.observe(ms(2));
        assert!(e.duration() > ms(7));
    }
}
