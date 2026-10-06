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
}
