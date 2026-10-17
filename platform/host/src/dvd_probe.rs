use std::{error::Error, io, path::Path};

use dvd_p4_dvd_ifo::{TitleSet, VideoManager};
use dvd_p4_host::drive::DriveSpec;
use dvd_p4_playback::vob_route::{self, TitleVobError};
use dvd_p4_udf::{UdfError, UdfFile, UdfReader};

use crate::dvd_source::DvdBlockDevice;

const MAX_IFO_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn inspect(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut udf = UdfReader::mount(DvdBlockDevice::open(&DriveSpec::Image(path.to_path_buf()))?)
        .map_err(invalid)?;
    let bytes = read_ifo(&mut udf, "VIDEO_TS.IFO")?;
    let manager = VideoManager::parse(&bytes).map_err(invalid)?;
    println!(
        "titles={} title_sets={}",
        manager.title_count(),
        manager.title_set_count()
    );
    if let Some(first) = manager.first_play().map_err(invalid)? {
        println!(
            "first_play_commands={:?}",
            first.command_counts().map_err(invalid)?
        );
    }
    inspect_menus("VMGM", manager.menus().map_err(invalid)?)?;
    for number in 1..=manager.title_count() {
        let title = manager.title(number).map_err(invalid)?;
        let name = format!("VTS_{:02}_0.IFO", title.title_set);
        let bytes = read_ifo(&mut udf, &name)?;
        let set = TitleSet::parse(&bytes).map_err(invalid)?;
        inspect_menus(
            &format!("VTSM {}", title.title_set),
            set.menus().map_err(invalid)?,
        )?;
        let local_title = u16::from(title.title_in_set);
        let chapters = set.chapter_count(local_title).map_err(invalid)?;
        if chapters != title.chapters {
            return Err(format!(
                "title {number}: VMG chapter count {} differs from VTS {chapters}",
                title.chapters
            )
            .into());
        }
        let sectors: u64 = vob_files(&mut udf, title.title_set)?
            .iter()
            .map(|file| file.information_length / 2048)
            .sum();
        println!(
            "title={number} vts={} vts_title={} chapters={chapters} angles={} playback_flags={:#04x} pgcs={} vob_sectors={sectors}",
            title.title_set,
            title.title_in_set,
            title.angles,
            title.playback_flags,
            set.pgc_count()
        );
        let first_pgc = set
            .pgc(set.chapter(local_title, 1).map_err(invalid)?.pgc)
            .map_err(invalid)?;
        for track in 1..=8 {
            if let Ok(Some(stream)) = set.audio(false, first_pgc, track) {
                println!(
                    "title={number} audio_track={track} codec={:?} channels={}",
                    stream.codec, stream.channels
                );
            }
        }
        for n in 1..=set.pgc_count() {
            let pgc = set.pgc(n).map_err(invalid)?;
            println!(
                "pgc={n} programs={} cells={} playback_mode={:#04x} still_seconds={} command_counts={:?}",
                pgc.program_count(),
                pgc.cell_count(),
                pgc.playback_mode(),
                pgc.still_seconds(),
                pgc.command_counts().map_err(invalid)?
            );
            for c in 1..=u16::from(pgc.cell_count()) {
                let cell = pgc.cell(c).map_err(invalid)?;
                if !vob_route::valid_cells(&[cell], sectors) {
                    return Err(
                        format!("PGC {n} cell {c}: sector range exceeds title VOB set").into(),
                    );
                }
                println!(
                    "pgc={n} cell={c} vob_id={} cell_id={} first_sector={} last_vobu_start={} last_sector={} category={:#06x} still_seconds={} command={}",
                    cell.vob_id,
                    cell.cell_id,
                    cell.first_sector.0,
                    cell.last_vobu_start.0,
                    cell.last_sector.0,
                    cell.category,
                    cell.still_seconds,
                    cell.command
                );
            }
        }
        for chapter in 1..=chapters {
            let entry = set.chapter(local_title, chapter).map_err(invalid)?;
            let pgc = set.pgc(entry.pgc).map_err(invalid)?;
            let cell_number = pgc.program_cell(entry.program).map_err(invalid)?;
            let cell = pgc.cell(u16::from(cell_number)).map_err(invalid)?;
            println!(
                "title={number} chapter={chapter} pgc={} program={} entry_cell={cell_number} first_sector={}",
                entry.pgc, entry.program, cell.first_sector.0
            );
        }
    }
    Ok(())
}

fn inspect_menus(
    label: &str,
    menus: Option<dvd_p4_dvd_ifo::Menus<'_>>,
) -> Result<(), Box<dyn Error>> {
    if let Some(menus) = menus {
        for n in 1..=menus.language_count() {
            let language = menus.language(n).map_err(invalid)?;
            println!(
                "menu_domain={label} language={} pgcs={}",
                String::from_utf8_lossy(&language.code),
                language.pgc_count()
            );
            for number in 1..=language.pgc_count() {
                let pgc = language.pgc(number).map_err(invalid)?;
                println!(
                    "menu_pgc={number} programs={} cells={} still={} commands={:?}",
                    pgc.program_count(),
                    pgc.cell_count(),
                    pgc.still_seconds(),
                    pgc.command_counts().map_err(invalid)?
                );
            }
        }
    }
    Ok(())
}

fn invalid(error: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{error:?}"))
}

pub(crate) fn read_ifo(
    udf: &mut UdfReader<DvdBlockDevice>,
    name: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let file = udf.find(&["VIDEO_TS", name]).map_err(invalid)?;
    let length = usize::try_from(file.information_length)?;
    if file.is_directory() || length == 0 || length > MAX_IFO_BYTES {
        return Err(format!("{name}: expected an IFO file of 1..={MAX_IFO_BYTES} bytes").into());
    }
    let mut bytes = vec![0; length.div_ceil(2048) * 2048];
    udf.read_file_blocks(file, 0, &mut bytes).map_err(invalid)?;
    bytes.truncate(length);
    Ok(bytes)
}

pub(crate) fn vob_files(
    udf: &mut UdfReader<DvdBlockDevice>,
    set: u8,
) -> Result<Vec<UdfFile>, Box<dyn Error>> {
    let parts = vob_route::title_vobs(set, |name| match udf.find(&["VIDEO_TS", name]) {
        Ok(file) => Ok(Some((file, file.information_length, file.is_directory()))),
        Err(UdfError::NotFound) => Ok(None),
        Err(error) => Err(invalid(error)),
    })
    .map_err(|error| match error {
        TitleVobError::Lookup(error) => Box::<dyn Error>::from(error),
        other => format!("title VOB set: {other:?}").into(),
    })?;
    let files = parts.into_iter().flatten().collect::<Vec<_>>();
    udf.device_mut().register_css_scope(set, &files)?;
    Ok(files)
}
