//! Read-only DVD metadata, key equality, and bounded stream-header checks.
//! Sources: `docs/DVD_NAVIGATION.md`, `docs/MPEG2.md`, `docs/CSS.md`.
//! No keys, sector payloads, pictures, or audio samples are printed or saved.
//! This local disc probe selects title 1, titles 2/10, and six menu variants.
#[cfg(target_os = "linux")]
#[path = "../../linux-scsi/examples/common/oracle.rs"]
mod oracle;
use dvd_p4_dvd_ifo::{ProgramChain, TitleSet, VideoManager};
use dvd_p4_host::drive::{DriveSpec, DriveTransport};
use dvd_p4_mmc::{DataDirection, DvdMmcDevice, MmcRequest, MmcTransport, commands, css};
use dvd_p4_playback::navigation::{Domain, Navigator, Route};
use dvd_p4_udf::{UdfFile, UdfReader};
use std::{error::Error, ffi::OsStr, io};
type Device = DvdMmcDevice<DriveTransport>;
type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn failure(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("DVD diagnosis: {error:?}"))
}
#[allow(clippy::too_many_lines)] // One ordered, read-only diagnostic run.
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 1 {
        return Err(io::Error::other("usage: dvd_diagnose DEVICE").into());
    }
    let source = DriveSpec::parse(OsStr::new(&args[0])).map_err(io::Error::other)?;
    let drive = Device::probe(source.open()?).map_err(failure)?;
    let mut volume = UdfReader::mount(drive).map_err(failure)?;
    let manager = read_ifo(&mut volume, "VIDEO_TS.IFO")?;
    let vm = VideoManager::parse(&manager).map_err(failure)?;
    println!(
        "titles={} sets={} manager_video={:?}",
        vm.title_count(),
        vm.title_set_count(),
        vm.menu_video()
    );
    println!("VMG video aspect bits={}", (manager[0x100] >> 2) & 3);
    if let Some(first) = vm.first_play().map_err(failure)? {
        dump_pgc("first-play", first)?;
    }
    let mut sets = Vec::new();
    let mut metadata_bytes = manager.len();
    for n in 1..=vm.title_set_count() {
        let bytes = read_ifo(&mut volume, &format!("VTS_{n:02}_0.IFO"))?;
        metadata_bytes += bytes.len();
        if metadata_bytes > 32 * 1024 * 1024 {
            return Err(io::Error::other("IFO metadata exceeds 32 MiB").into());
        }
        sets.push(bytes);
    }
    let main = vm.title(1).map_err(failure)?;
    let main_set = TitleSet::parse(&sets[usize::from(main.title_set - 1)]).map_err(failure)?;
    let main_chapter = main_set
        .chapter(u16::from(main.title_in_set), 1)
        .map_err(failure)?;
    let main_pgc = main_set.pgc(main_chapter.pgc).map_err(failure)?;
    let main_cells: Vec<_> = (1..=u16::from(main_pgc.cell_count()))
        .map(|n| main_pgc.cell(n))
        .collect::<std::result::Result<_, _>>()
        .map_err(failure)?;
    for n in 1..=vm.title_count() {
        let title = vm.title(n).map_err(failure)?;
        let set = TitleSet::parse(&sets[usize::from(title.title_set - 1)]).map_err(failure)?;
        println!(
            "title={n} vts={} local={} angles={} chapters={} video={:?}",
            title.title_set,
            title.title_in_set,
            title.angles,
            title.chapters,
            set.video(false)
        );
        if [1, 2, 10].contains(&n) {
            let chapter = set
                .chapter(u16::from(title.title_in_set), 1)
                .map_err(failure)?;
            dump_pgc(
                &format!("title {n} pgc {}", chapter.pgc),
                set.pgc(chapter.pgc).map_err(failure)?,
            )?;
        }
    }
    let set_count = vm.title_set_count();
    let mut menu_routes = Vec::new();
    for choice in 1..=6 {
        let mut chosen = Navigator::from_metadata(manager.clone(), sets.clone(), 32 * 1024 * 1024)?;
        chosen.machine.system[20] = 1;
        if let Some(mut route) = chosen.start()? {
            for _ in 0..16 {
                if route.position.domain == Domain::Title(1) && route.position.title == 15 {
                    chosen.machine.general[5] = choice;
                }
                let still = chosen.still(&route)?;
                println!("menu choice {choice}: {:?} still={still}", route.position);
                if route.position.domain == Domain::Menu(6)
                    && !menu_routes.iter().any(|previous: &Route| {
                        previous.position.domain == route.position.domain
                            && previous.position.pgc == route.position.pgc
                            && previous.position.first_cell == route.position.first_cell
                    })
                {
                    menu_routes.push(route.clone());
                }
                if still == 255 {
                    break;
                }
                match chosen.end(&route) {
                    Ok(Some(next)) => route = next,
                    result => {
                        println!("menu choice {choice} completion={result:?}");
                        break;
                    }
                }
            }
        }
    }
    let mut region_nav = Navigator::from_metadata(manager.clone(), sets.clone(), 32 * 1024 * 1024)?;
    region_nav.machine.system[20] = 1;
    let mut nav = Navigator::from_metadata(manager, sets, 32 * 1024 * 1024)?;
    let mut routes = Vec::new();
    routes.extend(menu_routes);
    match nav.start() {
        Ok(Some(mut route)) => {
            for _ in 0..8 {
                let still = nav.still(&route)?;
                println!(
                    "first-play resolved={:?} expected_video={:?} still={still} cells={:?}",
                    route.position, route.video, route.cells
                );
                routes.push(route.clone());
                if still == 255 {
                    println!("first-play holds for user input");
                    break;
                }
                match nav.end(&route) {
                    Ok(Some(next)) => route = next,
                    result => {
                        println!("first-play completion={result:?}");
                        break;
                    }
                }
            }
        }
        result => println!("first-play result={result:?}"),
    }
    match region_nav.start() {
        Ok(Some(mut route)) => {
            for _ in 0..8 {
                let still = region_nav.still(&route)?;
                println!(
                    "first-play with player region mask 1: {:?} still={still}",
                    route.position
                );
                routes.push(route.clone());
                if still == 255 {
                    println!("region 1 first-play holds for user input");
                    break;
                }
                match region_nav.end(&route) {
                    Ok(Some(next)) => route = next,
                    result => {
                        println!("region 1 first-play completion={result:?}");
                        break;
                    }
                }
            }
        }
        result => println!("region 1 first-play start={result:?}"),
    }
    for title in [2, 10] {
        nav.title(false, title, 1)?;
        let mut route = nav.route()?;
        for _ in 0..8 {
            println!(
                "walk from title {title}: {:?} audio={:?} video={:?}",
                route.position, route.audio, route.video
            );
            routes.push(route.clone());
            match nav.end(&route) {
                Ok(Some(next)) => route = next,
                result => {
                    println!("walk completion={result:?}");
                    break;
                }
            }
        }
    }
    if std::env::var_os("DVD_P4_DVD_METADATA_ONLY").is_some() {
        return Ok(());
    }
    let files = inventory(&mut volume, set_count)?;
    let mut device = volume.into_inner();
    let player = std::env::var("DVD_P4_CSS_PLAYER_KEY")
        .ok()
        .map(|s| dvd_p4_css::parse_key(&s))
        .transpose()
        .map_err(failure)?;
    let nonce = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    let disc = css::with_session(device.transport_mut(), &nonce, |_, _, _, block| {
        player
            .and_then(|key| dvd_p4_css::unlock_disc_key(block, &[key]))
            .ok_or(dvd_p4_mmc::MmcDeviceError::CssDiscKey)
    })
    .map_err(failure)?;
    #[cfg(target_os = "linux")]
    let reference = std::env::var_os("DVD_P4_CSS_ORACLE_LIB")
        .map(|path| {
            if std::env::var("DVDCSS_CACHE").as_deref() != Ok("off") {
                return Err(io::Error::other("set DVDCSS_CACHE=off for the oracle"));
            }
            oracle::Oracle::open(&path, OsStr::new(&args[0]))
        })
        .transpose()?;
    #[cfg(not(target_os = "linux"))]
    let reference = None::<()>;
    let mut probe = Probe {
        device,
        disc,
        nonce,
        keys: Vec::new(),
        reference,
    };
    for (name, file) in &files {
        let scope = if name == "VIDEO_TS.VOB" {
            0
        } else {
            name[4..6].parse::<u8>()?
        };
        for offset in [
            0,
            file.extent_blocks() / 2,
            file.extent_blocks().saturating_sub(32),
        ] {
            let count = (file.extent_blocks() - offset).min(32);
            if count != 0 {
                probe.window(
                    &format!("{name} offset={offset}"),
                    scope,
                    file.first_lba.0 + offset,
                    count,
                )?;
            }
        }
    }
    for route in &routes {
        inspect_route(&mut probe, &files, route)?;
    }
    for (index, cell) in main_cells.iter().enumerate() {
        inspect_cell(
            &mut probe,
            &files,
            Domain::Title(main.title_set),
            &format!("main physical cell {}", index + 1),
            cell,
        )?;
    }
    Ok(())
}
fn read_ifo(volume: &mut UdfReader<Device>, name: &str) -> Result<Vec<u8>> {
    let file = volume.find(&["VIDEO_TS", name]).map_err(failure)?;
    if file.information_length > 8 * 1024 * 1024 {
        return Err(io::Error::other("IFO too large").into());
    }
    let mut data = vec![0; usize::try_from(file.information_length)?.div_ceil(2048) * 2048];
    volume
        .read_file_blocks(file, 0, &mut data)
        .map_err(failure)?;
    data.truncate(usize::try_from(file.information_length)?);
    Ok(data)
}
fn dump_pgc(label: &str, pgc: ProgramChain<'_>) -> Result<()> {
    println!(
        "{label}: programs={} cells={} commands={:?} links={:?}",
        pgc.program_count(),
        pgc.cell_count(),
        pgc.command_counts(),
        pgc.links()
    );
    for (kind, name) in ["pre", "post", "cell"].iter().enumerate() {
        let commands = pgc.commands(kind).map_err(failure)?;
        let mut types = std::collections::BTreeMap::<u8, usize>::new();
        for command in commands.as_slice() {
            *types.entry(command[0] >> 5).or_default() += 1;
        }
        println!("{label} {name} command types={types:?}");
    }
    for program in 1..=u16::from(pgc.program_count()).min(6) {
        println!(
            "{label} program {program}: first_cell={}",
            pgc.program_cell(program).map_err(failure)?
        );
    }
    for number in 1..=u16::from(pgc.cell_count()) {
        println!(
            "{label} cell {number}: {:?}",
            pgc.cell(number).map_err(failure)?
        );
    }
    Ok(())
}
fn inventory(volume: &mut UdfReader<Device>, sets: u16) -> Result<Vec<(String, UdfFile)>> {
    let mut files = Vec::new();
    let names = std::iter::once("VIDEO_TS.VOB".to_owned())
        .chain((1..=sets).flat_map(|n| (0..=9).map(move |v| format!("VTS_{n:02}_{v}.VOB"))));
    for name in names {
        match volume.find(&["VIDEO_TS", &name]) {
            Ok(file) => {
                println!(
                    "extent {name}: first={} blocks={}",
                    file.first_lba.0,
                    file.extent_blocks()
                );
                files.push((name, file));
            }
            Err(dvd_p4_udf::UdfError::NotFound) => (),
            Err(error) => return Err(failure(error).into()),
        }
    }
    Ok(files)
}
struct Probe {
    device: Device,
    disc: dvd_p4_css::Key,
    nonce: [u8; 10],
    keys: Vec<(u8, dvd_p4_css::Key)>,
    #[cfg(target_os = "linux")]
    reference: Option<oracle::Oracle>,
    #[cfg(not(target_os = "linux"))]
    reference: Option<()>,
}
impl Probe {
    fn window(&mut self, label: &str, scope: u8, first: u32, count: u32) -> Result<()> {
        assert!((1..=32).contains(&count));
        let mut data = vec![0; usize::try_from(count)? * 2048];
        let completion = self
            .device
            .transport_mut()
            .execute(
                MmcRequest::new(
                    commands::read_12(first, count),
                    DataDirection::FromDrive,
                    count * 2048,
                    30_000,
                ),
                &mut data,
            )
            .map_err(failure)?;
        if !completion.is_good() || completion.residual != 0 {
            return Err(failure(completion).into());
        }
        let encrypted: Vec<_> = data
            .as_chunks::<2048>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, sector)| dvd_p4_css::is_scrambled(sector))
            .map(|(n, _)| n)
            .collect();
        if let Some(&index) = encrypted.first() {
            let started = std::time::Instant::now();
            let key = css::with_title_session(
                self.device.transport_mut(),
                &self.nonce,
                self.disc,
                first + u32::try_from(index)?,
            )
            .map_err(failure)?;
            let equal = self
                .keys
                .iter()
                .find(|(s, _)| *s == scope)
                .map(|(_, k)| *k == key);
            println!(
                "{label}: title_key_query_lba={} scope={scope} same_as_first_scope_key={equal:?} query_ms={}",
                first + u32::try_from(index)?,
                started.elapsed().as_millis()
            );
            if equal.is_none() {
                self.keys.push((scope, key));
            }
            for &index in &encrypted {
                dvd_p4_css::descramble(&mut data.as_chunks_mut::<2048>().0[index], key);
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(reference) = &self.reference {
            reference.compare(u64::from(first), &data)?;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = self.reference;
        println!(
            "{label}: checked_blocks={count} encrypted={} oracle={}",
            encrypted.len(),
            self.reference.is_some()
        );
        navigation_fields(label, &data);
        headers(label, &data)?;
        if count <= 8
            && let Some(binary) = std::env::var_os("DVD_P4_DVD_FFPROBE")
        {
            probe_binary(&binary, label, &data)?;
        }
        Ok(())
    }
}
fn navigation_fields(label: &str, data: &[u8]) {
    for sector in data.as_chunks::<2048>().0 {
        if sector[0x26..0x2d] == [0, 0, 1, 0xbf, 3, 0xd4, 0]
            && sector[0x400..0x407] == [0, 0, 1, 0xbf, 3, 0xfa, 1]
        {
            let word = |at| u16::from_be_bytes([sector[at], sector[at + 1]]);
            let dword =
                |at| u32::from_be_bytes(sector[at..at + 4].try_into().expect("bounded NAV field"));
            println!(
                "{label}: NAV logical={} end_offset={} vob={} cell={} ILVU_flags={:#06x} ILVU_end={} next_ILVU={} angles={:?} audio_sync0={:#06x}",
                dword(0x40b),
                dword(0x40f),
                word(0x41f),
                sector[0x422],
                word(0x427),
                dword(0x429),
                dword(0x42d),
                (0..3)
                    .map(|n| (dword(0x4bb + n * 6), word(0x4bf + n * 6)))
                    .collect::<Vec<_>>(),
                word(0x599)
            );
            println!(
                "{label}: HLI status={} group_word={:#06x} group_byte={:#04x} buttons={} parser={:?}",
                word(0x2d + 0x60) & 3,
                word(0x2d + 0x6e),
                sector[0x2d + 0x70],
                sector[0x2d + 0x71] & 63,
                dvd_p4_dvd_menu::nav::Nav::sector(sector)
                    .map(|nav| nav.map(|n| (n.highlights.status, n.highlights.count)))
            );
        }
    }
}
fn probe_binary(binary: &OsStr, label: &str, data: &[u8]) -> Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child=Command::new(binary).args(["-v","error","-f","mpeg","-i","pipe:0","-count_frames","-show_entries","stream=codec_name,width,height,display_aspect_ratio,nb_read_frames,sample_rate,channels","-of","json"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("oracle stdin absent"))?
        .write_all(data)?;
    let result = child.wait_with_output()?;
    println!(
        "{label}: ffprobe status={} streams={} diagnostics={}",
        result.status,
        String::from_utf8(result.stdout)?,
        String::from_utf8(result.stderr)?
    );
    Ok(())
}
fn headers(label: &str, data: &[u8]) -> Result<()> {
    use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};
    use dvd_p4_mpeg2::{
        StartCodeScanner, StartCodeUnitAssembler, parse_sequence_display_extension,
        parse_sequence_header,
    };
    let mut scratch = vec![0; MAX_UNIT_BYTES];
    let mut ps = ProgramStreamParser::new(&mut scratch);
    let mut video = Vec::new();
    let mut audio = std::collections::BTreeMap::<u8, usize>::new();
    let mut input = data;
    while !input.is_empty() {
        let progress = ps.push(input);
        input = &input[progress.consumed..];
        match progress.status {
            Status::Event(Event::Video { payload, .. }) => video.extend_from_slice(payload),
            Status::Event(Event::Audio { stream_id, .. }) => {
                *audio.entry(stream_id).or_default() += 1;
            }
            Status::Event(Event::PrivateStream1 { payload, .. }) if !payload.is_empty() => {
                *audio.entry(payload[0]).or_default() += 1;
            }
            Status::Error(error) => return Err(failure(error).into()),
            _ => (),
        }
    }
    let mut pictures = 0;
    StartCodeScanner::new().push(&video, |code| {
        if code.code == 0 {
            pictures += 1;
        }
    });
    let mut units = StartCodeUnitAssembler::new(MAX_UNIT_BYTES);
    units
        .push(&video, |unit| {
            if unit.start_code.code == 0xb3 {
                match parse_sequence_header(unit) {
                    Ok(h) => println!(
                        "{label}: MPEG width={} height={} aspect={:?} rate={:?}",
                        h.horizontal_size_value,
                        h.vertical_size_value,
                        h.aspect_ratio,
                        h.frame_rate
                    ),
                    Err(error) => println!("{label}: sequence error={error:?}"),
                }
            }
            if unit.start_code.code == 0xb5 && unit.payload.first().is_some_and(|b| b >> 4 == 2) {
                match parse_sequence_display_extension(unit) {
                    Ok(extension) => println!("{label}: sequence_display={:?}", extension.display),
                    Err(error) => println!("{label}: display extension error={error:?}"),
                }
            }
        })
        .map_err(failure)?;
    println!(
        "{label}: video_bytes={} picture_starts={pictures} audio_or_spu_packets={audio:?}",
        video.len()
    );
    Ok(())
}
fn inspect_route(probe: &mut Probe, files: &[(String, UdfFile)], route: &Route) -> Result<()> {
    for cell in &route.cells {
        inspect_cell(
            probe,
            files,
            route.position.domain,
            &format!("route {:?}", route.position),
            cell,
        )?;
    }
    Ok(())
}
fn inspect_cell(
    probe: &mut Probe,
    files: &[(String, UdfFile)],
    domain: Domain,
    label: &str,
    cell: &dvd_p4_dvd_ifo::Cell,
) -> Result<()> {
    let (scope, names): (u8, Vec<_>) = match domain {
        Domain::Manager => (
            0,
            files.iter().filter(|(n, _)| n == "VIDEO_TS.VOB").collect(),
        ),
        Domain::Menu(n) => (
            n,
            files
                .iter()
                .filter(|(name, _)| name == &format!("VTS_{n:02}_0.VOB"))
                .collect(),
        ),
        Domain::Title(n) => (
            n,
            files
                .iter()
                .filter(|(name, _)| {
                    name.starts_with(&format!("VTS_{n:02}_")) && !name.ends_with("_0.VOB")
                })
                .collect(),
        ),
    };
    let mut logical = cell.first_sector.0;
    for (name, file) in &names {
        if logical < file.extent_blocks() {
            let count = (cell.last_sector.0 - cell.first_sector.0 + 1)
                .min(file.extent_blocks() - logical)
                .min(32);
            probe.window(
                &format!("{label} cell {} {name} first={logical}", cell.cell_id),
                scope,
                file.first_lba.0 + logical,
                count,
            )?;
            break;
        }
        logical -= file.extent_blocks();
    }
    Ok(())
}
