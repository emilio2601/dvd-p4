//! Shared VOB naming and route checks. Sources: `docs/DVD_NAVIGATION.md`.
//! The platform owns UDF reads and the storage for resolved files.
use crate::navigation::Domain;
use dvd_p4_dvd_ifo::Cell;

pub const MAX_TITLE_PARTS: usize = 9;
pub const SECTOR_BYTES: u64 = 2_048;

/// A title VOB lookup or layout error.
#[derive(Debug)]
pub enum TitleVobError<E> {
    Lookup(E),
    Missing,
    Nonconsecutive { part: u8 },
    InvalidFile { part: u8 },
}

/// Gets the title VOB parts in order. A missing part ends the set.
///
/// The callback supplies file metadata without transferring UDF ownership.
/// # Errors
/// Rejects a missing first part, a later part after a gap, or an invalid file.
pub fn title_vobs<T, E>(
    title_set: u8,
    mut lookup: impl FnMut(&str) -> Result<Option<(T, u64, bool)>, E>,
) -> Result<[Option<T>; MAX_TITLE_PARTS], TitleVobError<E>> {
    let mut parts: [Option<T>; MAX_TITLE_PARTS] = std::array::from_fn(|_| None);
    let mut missing = false;
    for part in 1_u8..=9 {
        let slot = &mut parts[usize::from(part - 1)];
        let name = format!("VTS_{title_set:02}_{part}.VOB");
        match lookup(&name).map_err(TitleVobError::Lookup)? {
            Some((file, length, is_directory)) => {
                if missing {
                    return Err(TitleVobError::Nonconsecutive { part });
                }
                if !valid_file(length, is_directory) {
                    return Err(TitleVobError::InvalidFile { part });
                }
                *slot = Some(file);
            }
            None => missing = true,
        }
    }
    if parts[0].is_none() {
        return Err(TitleVobError::Missing);
    }
    Ok(parts)
}

/// Gets the single menu VOB filename for the selected domain.
#[must_use]
pub fn menu_vob_name(domain: Domain) -> Option<String> {
    match domain {
        Domain::Manager => Some("VIDEO_TS.VOB".to_owned()),
        Domain::Menu(title_set) => Some(format!("VTS_{title_set:02}_0.VOB")),
        Domain::Title(_) => None,
    }
}

/// Checks whether a UDF entry is a complete, nonempty VOB file.
#[must_use]
pub const fn valid_file(length: u64, is_directory: bool) -> bool {
    !is_directory && length != 0 && length.is_multiple_of(SECTOR_BYTES)
}

/// Checks inclusive cell sector bounds against the selected VOB set.
#[must_use]
pub fn valid_cells(cells: &[Cell], total_sectors: u64) -> bool {
    !cells.is_empty()
        && cells.iter().all(|cell| {
            cell.first_sector.0 <= cell.last_sector.0
                && u64::from(cell.last_sector.0) < total_sectors
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_dvd_ifo::VobSector;

    #[test]
    fn title_parts_reject_gap() {
        let error = title_vobs::<u8, ()>(1, |name| {
            Ok(match name {
                "VTS_01_1.VOB" => Some((1, SECTOR_BYTES, false)),
                "VTS_01_3.VOB" => Some((3, SECTOR_BYTES, false)),
                _ => None,
            })
        })
        .unwrap_err();
        assert!(matches!(error, TitleVobError::Nonconsecutive { part: 3 }));
    }

    #[test]
    fn title_parts_reject_empty_and_unaligned() {
        for length in [0, SECTOR_BYTES + 1] {
            let error = title_vobs::<u8, ()>(1, |name| {
                Ok((name == "VTS_01_1.VOB").then_some((1, length, false)))
            })
            .unwrap_err();
            assert!(matches!(error, TitleVobError::InvalidFile { part: 1 }));
        }
    }

    #[test]
    fn menu_names_and_inclusive_cell_bounds() {
        assert_eq!(
            menu_vob_name(Domain::Manager).as_deref(),
            Some("VIDEO_TS.VOB")
        );
        assert_eq!(
            menu_vob_name(Domain::Menu(2)).as_deref(),
            Some("VTS_02_0.VOB")
        );
        assert_eq!(menu_vob_name(Domain::Title(2)), None);

        let mut cell = Cell {
            category: 0,
            still_seconds: 0,
            command: 0,
            first_sector: VobSector(0),
            last_vobu_start: VobSector(0),
            last_sector: VobSector(3),
            vob_id: 1,
            cell_id: 1,
        };
        assert!(valid_cells(&[cell], 4));
        assert!(!valid_cells(&[cell], 3));
        cell.first_sector = VobSector(4);
        assert!(!valid_cells(&[cell], 5));
    }
}
