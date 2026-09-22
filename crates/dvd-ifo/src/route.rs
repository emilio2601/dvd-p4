//! Bounded reads in a selected cell. Address rules: `docs/DVD_FORMATS.md`.

/// One read in one VOB file, relative to that file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VobRead {
    pub file: usize,
    pub block: u32,
    pub blocks: u32,
}

/// Maps a title-relative sector and clips a read at a file boundary.
#[must_use]
pub fn locate_vob(
    extents: impl IntoIterator<Item = u64>,
    mut sector: u64,
    requested: u64,
) -> Option<VobRead> {
    if requested == 0 {
        return None;
    }
    for (file, blocks) in extents.into_iter().enumerate() {
        if sector < blocks {
            return Some(VobRead {
                file,
                block: sector.try_into().ok()?,
                blocks: requested.min(blocks - sector).try_into().ok()?,
            });
        }
        sector -= blocks;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_clip_at_files_and_selected_cell_end() {
        let mut sector = 1;
        let mut reads = [None; 3];
        for slot in &mut reads {
            let read = locate_vob([3, 5], sector, (7 - sector).min(2)).unwrap();
            sector += u64::from(read.blocks);
            *slot = Some(read);
        }
        assert_eq!(sector, 7);
        assert_eq!(
            reads,
            [
                Some(VobRead {
                    file: 0,
                    block: 1,
                    blocks: 2
                }),
                Some(VobRead {
                    file: 1,
                    block: 0,
                    blocks: 2
                }),
                Some(VobRead {
                    file: 1,
                    block: 2,
                    blocks: 2
                }),
            ]
        );
        assert!(locate_vob([3, 5], 8, 1).is_none());
        assert!(locate_vob([3, 5], 0, 0).is_none());
    }
}
