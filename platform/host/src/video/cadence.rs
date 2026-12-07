//! Field deadlines from H.262 (02/2000), second edition, clauses 7.12 and 8.2.1.

use dvd_p4_mpeg2::{FieldParity, PresentationCadence};
use dvd_p4_player_core::presentation::VideoFrame;

#[derive(Clone, Copy, Debug)]
pub(super) struct CadenceState {
    pub frame: VideoFrame,
    pub cadence: PresentationCadence,
    pub unit: u8,
}

impl CadenceState {
    pub fn count(self) -> u8 {
        match self.cadence {
            PresentationCadence::ProgressiveFrames { count }
            | PresentationCadence::InterlacedFields { count, .. } => count,
        }
    }

    pub fn start(self, unit: u8) -> u64 {
        self.frame.pts_90khz.saturating_add(
            u64::from(self.frame.duration_90khz) * u64::from(unit) / u64::from(self.count()),
        )
    }

    pub fn next(self) -> Option<u64> {
        (self.unit + 1 < self.count()).then(|| self.start(self.unit + 1))
    }

    /// Selects the current field after a delayed event-loop turn.
    pub fn advance_to(&mut self, pts: u64) -> bool {
        let before = self.unit;
        while self.next().is_some_and(|next| next <= pts) {
            self.unit += 1;
        }
        self.unit != before
    }

    /// Advances exactly one submitted field. A later picture must not erase it.
    pub fn advance_one(&mut self, pts: u64) -> bool {
        if self.next().is_some_and(|next| next <= pts) {
            self.unit += 1;
            true
        } else {
            false
        }
    }

    pub fn parity(self) -> Option<u8> {
        match self.cadence {
            PresentationCadence::ProgressiveFrames { .. } => None,
            PresentationCadence::InterlacedFields { first, .. } => {
                Some(u8::from(first == FieldParity::Bottom) ^ (self.unit & 1))
            }
        }
    }

    pub fn interlaced_samples(self) -> bool {
        matches!(
            self.cadence,
            PresentationCadence::InterlacedFields {
                progressive_frame: false,
                ..
            }
        )
    }
}

// The P4 wire format carries picture flags and total duration, not the full
// decoded cadence. Progressive pictures keep their complete image.
pub(super) fn wire_cadence(frame: VideoFrame) -> PresentationCadence {
    PresentationCadence::InterlacedFields {
        first: if frame.picture_flags & VideoFrame::TOP_FIELD_FIRST == 0 {
            FieldParity::Bottom
        } else {
            FieldParity::Top
        },
        count: if frame.picture_flags & VideoFrame::REPEAT_FIRST_FIELD == 0 {
            2
        } else {
            3
        },
        progressive_frame: frame.picture_flags & VideoFrame::PROGRESSIVE_FRAME != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_first_field_and_keeps_integer_deadlines_inside_the_picture() {
        let mut state = CadenceState {
            frame: VideoFrame {
                epoch: 1,
                pts_90khz: 900,
                duration_90khz: 4505,
                data_len: 0,
                picture_flags: 0,
            },
            cadence: PresentationCadence::InterlacedFields {
                first: FieldParity::Top,
                count: 3,
                progressive_frame: true,
            },
            unit: 0,
        };
        for (unit, pts, parity) in [(0, 900, 0), (1, 2401, 1), (2, 3903, 0)] {
            state.unit = unit;
            assert_eq!(state.start(unit), pts);
            assert_eq!(state.parity(), Some(parity));
        }
        assert_eq!(state.next(), None);
        state.cadence = PresentationCadence::InterlacedFields {
            first: FieldParity::Bottom,
            count: 2,
            progressive_frame: false,
        };
        state.unit = 0;
        assert_eq!(state.parity(), Some(1));
        assert!(state.interlaced_samples());
    }

    #[test]
    fn overdue_fields_coalesce_but_timely_fields_keep_their_parity() {
        let mut state = CadenceState {
            frame: VideoFrame {
                epoch: 1,
                pts_90khz: 0,
                duration_90khz: 4500,
                data_len: 0,
                picture_flags: 0,
            },
            cadence: PresentationCadence::InterlacedFields {
                first: FieldParity::Top,
                count: 3,
                progressive_frame: false,
            },
            unit: 0,
        };
        assert!(!state.advance_to(1499));
        assert!(state.advance_to(1500));
        assert_eq!(state.parity(), Some(1));
        state.unit = 0;
        assert!(state.advance_to(4500));
        assert_eq!(state.unit, 2);
        assert_eq!(state.parity(), Some(0));
        assert!(!state.advance_to(9000));
    }
    #[test]
    fn native_swaps_preserve_each_pending_field_without_a_successor() {
        for first in [FieldParity::Top, FieldParity::Bottom] {
            let mut state = CadenceState {
                frame: VideoFrame {
                    epoch: 1,
                    pts_90khz: 48_003,
                    duration_90khz: 4_505,
                    data_len: 0,
                    picture_flags: 0,
                },
                cadence: PresentationCadence::InterlacedFields {
                    first,
                    count: 3,
                    progressive_frame: true,
                },
                unit: 0,
            };
            let initial = state.parity();
            assert!(!state.advance_one(49_503));
            // The next picture is already due. Its activation must wait for both
            // retained fields, each with its own swap, including the repeat.
            assert!(state.advance_one(52_508));
            assert_ne!(state.parity(), initial);
            assert_eq!(state.unit, 1);
            assert!(state.advance_one(52_508));
            assert_eq!(state.parity(), initial);
            assert_eq!(state.unit, 2);
            assert!(!state.advance_one(52_508));
            assert_eq!(state.next(), None);
        }
    }

    #[test]
    fn late_native_picture_keeps_both_parities_for_either_scan_phase() {
        for first in [FieldParity::Top, FieldParity::Bottom] {
            for scan_first in 0..2 {
                let mut state = CadenceState {
                    frame: VideoFrame {
                        epoch: 1,
                        pts_90khz: 90_000,
                        duration_90khz: 4505,
                        picture_flags: 0,
                        data_len: 0,
                    },
                    cadence: PresentationCadence::InterlacedFields {
                        first,
                        count: 3,
                        progressive_frame: true,
                    },
                    unit: 0,
                };
                let mut raster = [false; 2];
                let mut seen = [false; 2];
                for refresh in 0..3 {
                    raster[usize::from(state.parity().unwrap())] = true;
                    let scan = (scan_first + refresh) % 2;
                    seen[scan] |= raster[scan];
                    if refresh < 2 {
                        assert!(state.advance_one(100_000));
                    }
                }
                assert_eq!(seen, [true, true]);
                assert_eq!(state.next(), None);
            }
        }
    }
}
