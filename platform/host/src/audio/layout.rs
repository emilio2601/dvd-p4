//! Local PCM speaker order. The companion wire format remains stereo.
use std::{fmt, str::FromStr};

/// Device channels in order, as indices into FL, FR, FC, LFE, SL, SR PCM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SurroundMap([usize; 6]);
impl SurroundMap {
    /// Standard interleaved 5.1 order: FL, FR, FC, LFE, SL, SR.
    pub const STANDARD: Self = Self([0, 1, 2, 3, 4, 5]);
    /// Returns the source index for each device channel.
    #[must_use]
    pub const fn indices(self) -> [usize; 6] {
        self.0
    }
    pub(super) fn from_indices(indices: [usize; 6]) -> Option<Self> {
        let mut sorted = indices;
        sorted.sort_unstable();
        (sorted == [0, 1, 2, 3, 4, 5]).then_some(Self(indices))
    }
}
impl FromStr for SurroundMap {
    type Err = &'static str;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut indices = [0; 6];
        let parts: Vec<_> = text.split(',').collect();
        if parts.len() != 6 {
            return Err("speaker map needs FL,FR,FC,LFE,SL,SR in device order");
        }
        for (index, part) in parts.into_iter().enumerate() {
            indices[index] = match part.to_ascii_uppercase().as_str() {
                "FL" => 0,
                "FR" => 1,
                "FC" => 2,
                "LFE" => 3,
                "SL" => 4,
                "SR" => 5,
                _ => return Err("unknown speaker label; use FL,FR,FC,LFE,SL,SR"),
            };
        }
        Self::from_indices(indices).ok_or("speaker map must contain each speaker exactly once")
    }
}
impl fmt::Display for SurroundMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = ["FL", "FR", "FC", "LFE", "SL", "SR"];
        for (n, index) in self.0.iter().enumerate() {
            if n != 0 {
                f.write_str(",")?;
            }
            f.write_str(names[*index])?;
        }
        Ok(())
    }
}

/// Preferred local device output. Automatic mode requires a known speaker map.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputPreference {
    #[default]
    Auto,
    Stereo,
    Surround(SurroundMap),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_permutations_and_rejects_ambiguous_maps() {
        assert_eq!("FL,FR,FC,LFE,SL,SR".parse(), Ok(SurroundMap::STANDARD));
        assert_eq!(
            "FL,FC,FR,SL,SR,LFE"
                .parse::<SurroundMap>()
                .unwrap()
                .indices(),
            [0, 2, 1, 4, 5, 3]
        );
        for text in ["", "FL,FR", "FL,FR,FC,LFE,SL,SL", "FL,FR,FC,LFE,X,SR"] {
            assert!(text.parse::<SurroundMap>().is_err());
        }
    }
}
