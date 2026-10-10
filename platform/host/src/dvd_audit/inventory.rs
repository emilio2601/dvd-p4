//! Inventory through existing checked IFO and UDF parsers.
use super::{Counts, DvdBlockDevice, Result};
use dvd_p4_dvd_ifo::{Menus, ProgramChain, TitleSet, VideoManager};
use dvd_p4_dvd_menu::vm::Machine;
use dvd_p4_udf::{UdfFile, UdfReader};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write;
pub(super) fn audio_count(bytes: &[u8], menu: bool) -> Result<u16> {
    let at = if menu { 0x102 } else { 0x202 };
    let pair: [u8; 2] = bytes
        .get(at..at + 2)
        .ok_or("missing audio count")?
        .try_into()?;
    let count = u16::from_be_bytes(pair);
    if count > 8 {
        return Err("audio count exceeds eight".into());
    }
    Ok(count)
}
fn audio(counts: &mut Counts, context: &str, bytes: &[u8], menu: bool, chain: ProgramChain<'_>) {
    match audio_count(bytes, menu) {
        Ok(count) => {
            for number in 1..=count {
                let value = if bytes.starts_with(b"DVDVIDEO-VMG") {
                    VideoManager::parse(bytes).and_then(|vm| vm.menu_audio(chain, number))
                } else {
                    TitleSet::parse(bytes).and_then(|set| set.audio(menu, chain, number))
                };
                match value {
                    Ok(Some(value)) => counts.feature(
                        format!("audio menu={menu} track={number} {value:?}"),
                        context,
                    ),
                    Ok(None) => {}
                    Err(error) => rejected(counts, context, error),
                }
            }
        }
        Err(error) => counts.finding(format!("metadata_audio_count_rejection {error}"), context),
    }
}

fn read_named(
    udf: &mut UdfReader<DvdBlockDevice>,
    files: &BTreeMap<String, UdfFile>,
    name: &str,
) -> Result<Vec<u8>> {
    let file = *files
        .get(name)
        .ok_or_else(|| format!("missing metadata file {name}"))?;
    let length = usize::try_from(file.information_length)?;
    if file.is_directory() || length == 0 || length > 8 * 1024 * 1024 {
        return Err("metadata file exceeds 8 MiB or is empty".into());
    }
    let mut bytes = vec![0; length.div_ceil(2048) * 2048];
    udf.read_file_blocks(file, 0, &mut bytes)
        .map_err(super::invalid)?;
    bytes.truncate(length);
    Ok(bytes)
}
pub(super) struct Vob {
    pub name: String,
    pub file: UdfFile,
    pub scope: u8,
    pub origin: u64,
}
pub(super) struct Inventory {
    pub manager: Vec<u8>,
    pub sets: Vec<Vec<u8>>,
    pub vobs: Vec<Vob>,
    pub counts: Counts,
    pub identity: String,
}
fn rejected(counts: &mut Counts, context: &str, error: impl std::fmt::Debug) {
    counts.finding(format!("metadata_rejection {error:?}"), context);
}
/// Checks a command with its condition removed, in a private machine only.
/// This is a support probe, not authored navigation execution.
pub(super) fn command(counts: &mut Counts, context: &str, mut bytes: [u8; 8]) {
    let kind = bytes[0] >> 5;
    let set = bytes[0] & 15;
    let operation = bytes[1] & 15;
    counts.feature(
        format!(
            "vm kind={kind} set={set} operation={operation} conditional={}",
            bytes[1] & 0x70 != 0
        ),
        context,
    );
    bytes[1] &= 0x8f;
    let mut unsupported = false;
    for value in [0, 1, 0xffff] {
        let mut machine = Machine::default();
        machine.general.fill(value);
        // Register-dependent values do not establish a malformed command.
        unsupported |= machine.execute(bytes) == Err(dvd_p4_dvd_menu::Error::Unsupported);
    }
    if unsupported {
        counts.finding(
            format!("vm_support_probe kind={kind} set={set} operation={operation}"),
            context,
        );
    }
}
fn pgc(counts: &mut Counts, context: &str, chain: ProgramChain<'_>) {
    counts.feature(
        format!(
            "pgc cells={} programs={} mode={} still={} uop={:#x}",
            chain.cell_count(),
            chain.program_count(),
            chain.playback_mode(),
            chain.still_seconds(),
            chain.prohibited_operations()
        ),
        context,
    );
    for kind in 0..3 {
        match chain.commands(kind) {
            Ok(commands) => {
                for (n, &bytes) in commands.as_slice().iter().enumerate() {
                    command(
                        counts,
                        &format!("{context} table={kind} command={}", n + 1),
                        bytes,
                    );
                }
            }
            Err(error) => rejected(counts, context, error),
        }
    }
    for number in 1..=u16::from(chain.cell_count()) {
        match chain.cell(number) {
            Ok(cell) => counts.feature(
                format!(
                    "cell category={:#x} still={}",
                    cell.category, cell.still_seconds
                ),
                &format!(
                    "{context} cell={number} sectors={}..={} vob={} cell_id={}",
                    cell.first_sector.0, cell.last_sector.0, cell.vob_id, cell.cell_id
                ),
            ),
            Err(error) => rejected(counts, context, error),
        }
    }
}
fn menus(
    counts: &mut Counts,
    context: &str,
    tables: std::result::Result<Option<Menus<'_>>, dvd_p4_dvd_ifo::Error>,
    bytes: &[u8],
) {
    match tables {
        Ok(Some(menus)) => {
            for n in 1..=menus.language_count() {
                match menus.language(n) {
                    Ok(language) => {
                        let context = format!("{context} language={:?}", language.code);
                        for number in 1..=language.pgc_count() {
                            match language.pgc(number) {
                                Ok(chain) => {
                                    let context = format!("{context} pgc={number}");
                                    pgc(counts, &context, chain);
                                    audio(counts, &context, bytes, true, chain);
                                }
                                Err(error) => rejected(counts, &context, error),
                            }
                        }
                    }
                    Err(error) => rejected(counts, context, error),
                }
            }
        }
        Ok(None) => {}
        Err(error) => rejected(counts, context, error),
    }
}
#[allow(clippy::too_many_lines)] // Ordered inventory phases share one bounded metadata cache.
pub(super) fn load(udf: &mut UdfReader<DvdBlockDevice>) -> Result<Inventory> {
    let directory = udf.find(&["VIDEO_TS"]).map_err(super::invalid)?;
    let mut entries = Vec::new();
    udf.visit_directory(directory, |name, entry| {
        entries.push((name.to_vec(), entry));
    })
    .map_err(super::invalid)?;
    let mut files = BTreeMap::new();
    for (name, entry) in entries {
        if name.first() != Some(&8) {
            return Err("audit requires compressed Unicode 8 file names".into());
        }
        let name: String = name[1..].iter().map(|&byte| char::from(byte)).collect();
        let file = udf.resolve_entry(entry).map_err(super::invalid)?;
        if files.insert(name, file).is_some() {
            return Err("duplicate VIDEO_TS directory name".into());
        }
    }
    let manager = read_named(udf, &files, "VIDEO_TS.IFO")?;
    let vm = VideoManager::parse(&manager).map_err(super::invalid)?;
    let mut counts = Counts::default();
    counts.feature(
        format!(
            "vmg titles={} sets={} prohibited_regions={:#x}",
            vm.title_count(),
            vm.title_set_count(),
            vm.prohibited_regions()
        ),
        "VIDEO_TS.IFO",
    );
    menus(&mut counts, "VMGM", vm.menus(), &manager);
    match vm.first_play() {
        Ok(Some(chain)) => pgc(&mut counts, "first_play", chain),
        Ok(None) => {}
        Err(error) => rejected(&mut counts, "first_play", error),
    }
    let mut digest = Sha256::new();
    digest.update(&manager);
    let mut sets = Vec::new();
    let mut vobs = Vec::new();
    for scope in 0..=99_u8 {
        let name = if scope == 0 {
            "VIDEO_TS.IFO".to_owned()
        } else {
            format!("VTS_{scope:02}_0.IFO")
        };
        let exists = files.contains_key(&name);
        if exists {
            let bytes = if scope == 0 {
                manager.clone()
            } else {
                read_named(udf, &files, &name)?
            };
            digest.update(name.as_bytes());
            digest.update(&bytes);
            let backup = name.replace(".IFO", ".BUP");
            match read_named(udf, &files, &backup) {
                Ok(bup) if bup == bytes => counts.feature("ifo_backup_equal", &name),
                Ok(_) => counts.finding("ifo_backup_mismatch", &name),
                Err(error) => rejected(&mut counts, &backup, error),
            }
            if scope != 0 {
                match TitleSet::parse(&bytes) {
                    Ok(set) => {
                        menus(&mut counts, &name, set.menus(), &bytes);
                        for number in 1..=set.pgc_count() {
                            let context = format!("{name} pgc={number}");
                            let chain = match set.pgc(number) {
                                Ok(chain) => chain,
                                Err(error) => {
                                    rejected(&mut counts, &context, error);
                                    continue;
                                }
                            };
                            pgc(&mut counts, &context, chain);
                            audio(&mut counts, &context, &bytes, false, chain);
                            match set.subtitle_count() {
                                Ok(count) => {
                                    for track in 0..count {
                                        match set.subtitle(track) {
                                            Ok(subtitle) => counts.feature(
                                                format!("subtitle {subtitle:?}"),
                                                &context,
                                            ),
                                            Err(error) => rejected(&mut counts, &context, error),
                                        }
                                        for aspect in [
                                            dvd_p4_dvd_ifo::Aspect::Standard,
                                            dvd_p4_dvd_ifo::Aspect::Wide,
                                        ] {
                                            match chain.subpicture(track, aspect) {
                                            Ok(Some(stream)) => counts.feature(format!("subtitle_mapping track={track} aspect={aspect:?} stream={stream}"), &context),
                                            Ok(None) => {},
                                            Err(error) => rejected(&mut counts, &context, error),
                                        }
                                        }
                                    }
                                }
                                Err(error) => rejected(&mut counts, &context, error),
                            }
                        }
                        for menu in [false, true] {
                            if menu && !files.contains_key(&format!("VTS_{scope:02}_0.VOB")) {
                                continue;
                            }
                            match set.video(menu) {
                                Ok(video) => counts.feature(
                                    format!("video_attributes menu={menu} {video:?}"),
                                    &name,
                                ),
                                Err(error) => rejected(&mut counts, &name, error),
                            }
                        }
                    }
                    Err(error) => rejected(&mut counts, &name, error),
                }
                if u16::from(scope) <= vm.title_set_count() {
                    if sets.iter().map(Vec::len).sum::<usize>() + bytes.len() > 32 * 1024 * 1024 {
                        return Err("IFO inventory exceeds 32 MiB".into());
                    }
                    sets.push(bytes);
                } else {
                    counts.finding("unreferenced_title_set", &name);
                }
            }
        } else if scope != 0 && u16::from(scope) <= vm.title_set_count() {
            return Err(format!("declared title set missing: {name}").into());
        }
        let mut title_origin = 0;
        for part in 0..=if scope == 0 { 0 } else { 9 } {
            let name = if scope == 0 {
                "VIDEO_TS.VOB".to_owned()
            } else {
                format!("VTS_{scope:02}_{part}.VOB")
            };
            if let Some(file) = files.get(&name).copied() {
                if file.is_directory() || !file.information_length.is_multiple_of(2048) {
                    counts.finding("invalid_vob_extent", &name);
                    continue;
                }
                digest.update(name.as_bytes());
                digest.update(file.first_lba.0.to_be_bytes());
                digest.update(file.information_length.to_be_bytes());
                vobs.push(Vob {
                    name,
                    file,
                    scope,
                    origin: if part == 0 { 0 } else { title_origin },
                });
                if part != 0 {
                    title_origin += file.information_length / 2048;
                }
            }
        }
    }
    for n in 1..=vm.title_count() {
        counts.feature(
            format!("title={n} {:?}", vm.title(n).map_err(super::invalid)?),
            "VIDEO_TS.IFO",
        );
    }
    for (name, file) in &files {
        counts.feature(
            format!(
                "directory_file bytes={} allocated_blocks={} directory={}",
                file.information_length,
                file.extent_blocks(),
                file.is_directory()
            ),
            name,
        );
        if std::path::Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("VOB"))
            && !vobs.iter().any(|vob| &vob.name == name)
        {
            counts.finding("unscanned_nonstandard_vob", name);
        }
    }
    vobs.sort_by_key(|vob| vob.file.first_lba);
    let mut identity = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(&mut identity, "{byte:02x}")?;
    }
    Ok(Inventory {
        manager,
        sets,
        vobs,
        counts,
        identity,
    })
}
