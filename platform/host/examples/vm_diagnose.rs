//! Bounded read-only VM table probe. Saves no media or authored command bytes.
//! Syntax: `DVDInfo` `vmi.html` and `sprm.html`; see `docs/DVD_NAVIGATION.md`.
use dvd_p4_dvd_ifo::{TitleSet, VideoManager};
use dvd_p4_dvd_menu::vm::{Action, Machine};
use dvd_p4_host::drive::DriveSpec;
use dvd_p4_mmc::DvdMmcDevice;
use dvd_p4_playback::navigation::Navigator;
use dvd_p4_udf::UdfReader;
use std::{error::Error, ffi::OsStr, io};

fn invalid(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("VM probe: {error:?}"))
}
fn trace(mut machine: Machine, commands: &[[u8; 8]]) {
    let mut line = 0;
    for _ in 0..1024 {
        let Some(&c) = commands.get(line) else { break };
        let result = machine.execute(c);
        println!(
            "line={} kind={} set={} operation={} conditional={} result={result:?} gprm={:?} streams={:?}",
            line + 1,
            c[0] >> 5,
            c[0] & 15,
            c[1] & 15,
            c[1] & 0x70 != 0,
            machine.general,
            &machine.system[1..4]
        );
        if c[0] >> 5 == 3 && c[0] & 15 == 1 {
            println!(
                "Move destination={} direct={} source={}",
                c[3],
                c[0] & 16 != 0,
                if c[0] & 16 != 0 {
                    u16::from_be_bytes([c[4], c[5]])
                } else {
                    u16::from(c[5])
                }
            );
        }
        if c[0] >> 5 == 0 && c[1] & 15 == 3 {
            println!("SetTmpPML level={} target_line={}", c[6] & 15, c[7]);
        }
        if c[0] >> 5 == 2 && c[0] & 15 == 1 {
            for (name, v) in ["audio", "subtitle", "angle"].into_iter().zip(&c[3..6]) {
                if v & 128 != 0 {
                    println!(
                        "SetSTN {name} direct={} operand={}",
                        c[0] & 16 != 0,
                        v & 127
                    );
                }
            }
        }
        match result {
            Ok(Action::Continue) => line += 1,
            Ok(Action::Goto(n)) if n != 0 && usize::from(n) <= commands.len() => {
                line = usize::from(n - 1);
            }
            _ => return,
        }
    }
}
fn advance_intros(navigator: &mut Navigator<&[u8]>) {
    let mut probe_route = navigator.route().ok();
    for _ in 0..16 {
        let Some(route) = probe_route.take() else {
            break;
        };
        if route.position.domain != dvd_p4_playback::navigation::Domain::Manager {
            break;
        }
        let previous = (route.position.pgc, route.position.first_cell);
        match navigator.end(&route) {
            Ok(next) => {
                probe_route = next;
            }
            Err(error) => {
                println!("completion_probe={error}");
                break;
            }
        }
        println!(
            "completion_position={:?} gprm={:?} streams={:?}",
            navigator.position,
            navigator.machine.general,
            &navigator.machine.system[1..4]
        );
        if (navigator.position.pgc, navigator.position.first_cell) == previous {
            break;
        }
    }
}
#[allow(clippy::too_many_lines)]
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !(4..=5).contains(&args.len()) {
        return Err(
            "usage: vm_diagnose DEVICE manager|menu:N|title:N PGC TABLE [GPRM=VALUE,sSPRM=VALUE,...]".into(),
        );
    }
    let source = DriveSpec::parse(OsStr::new(&args[0]))?;
    let drive = DvdMmcDevice::probe(source.open()?).map_err(invalid)?;
    let mut udf = UdfReader::mount(drive).map_err(invalid)?;
    let mut read = |name: &str| -> Result<Vec<u8>, Box<dyn Error>> {
        let file = udf.find(&["VIDEO_TS", name]).map_err(invalid)?;
        let length = usize::try_from(file.information_length)?;
        if length == 0 || length > 8 * 1024 * 1024 {
            return Err("IFO size limit".into());
        }
        let mut bytes = vec![0; length.div_ceil(2048) * 2048];
        udf.read_file_blocks(file, 0, &mut bytes).map_err(invalid)?;
        bytes.truncate(length);
        Ok(bytes)
    };
    let manager = read("VIDEO_TS.IFO")?;
    let vmg = VideoManager::parse(&manager).map_err(invalid)?;
    let mut sets = Vec::new();
    for set in 1..=vmg.title_set_count() {
        sets.push(read(&format!("VTS_{set:02}_0.IFO"))?);
    }
    let mut navigator = Navigator::from_metadata(
        manager.as_slice(),
        sets.iter().map(Vec::as_slice).collect(),
        32 * 1024 * 1024,
    )?;
    navigator.machine.seed_random(1);
    let route = navigator.start()?;
    println!(
        "first_play={:?} gprm={:?} streams={:?}",
        route.map(|r| r.position),
        navigator.machine.general,
        &navigator.machine.system[1..4]
    );
    advance_intros(&mut navigator);
    if let Some(override_arg) = args.get(4) {
        for override_arg in override_arg.split(',') {
            let (index, value) = override_arg.split_once('=').ok_or("expected GPRM=VALUE")?;
            let register = if let Some(index) = index.strip_prefix('s') {
                navigator.machine.system.get_mut(index.parse::<usize>()?)
            } else {
                navigator.machine.general.get_mut(index.parse::<usize>()?)
            }
            .ok_or("invalid register")?;
            *register = value.parse()?;
        }
    }
    let pgc = args[2].parse()?;
    let kind: usize = args[3].parse()?;
    if kind > 2 {
        return Err("TABLE must be 0 (pre), 1 (post), or 2 (cell)".into());
    }
    let chain = if args[1] == "manager" {
        vmg.menus()
            .map_err(invalid)?
            .ok_or("no manager menus")?
            .preferred(*b"en")
            .map_err(invalid)?
            .pgc(pgc)
            .map_err(invalid)?
    } else {
        let (domain, number) = args[1].split_once(':').ok_or("invalid domain")?;
        let number: usize = number.parse()?;
        let vts = TitleSet::parse(
            sets.get(number.checked_sub(1).ok_or("zero title set")?)
                .ok_or("missing set")?,
        )
        .map_err(invalid)?;
        match domain {
            "menu" => vts
                .menus()
                .map_err(invalid)?
                .ok_or("no set menus")?
                .preferred(*b"en")
                .map_err(invalid)?
                .pgc(pgc)
                .map_err(invalid)?,
            "title" => vts.pgc(pgc).map_err(invalid)?,
            _ => return Err("invalid domain".into()),
        }
    };
    trace(
        navigator.machine.clone(),
        chain.commands(kind).map_err(invalid)?.as_slice(),
    );
    if kind == 0 {
        let domain = if args[1] == "manager" {
            dvd_p4_playback::navigation::Domain::Manager
        } else {
            let (domain, number) = args[1].split_once(':').ok_or("invalid domain")?;
            match domain {
                "menu" => dvd_p4_playback::navigation::Domain::Menu(number.parse()?),
                "title" => dvd_p4_playback::navigation::Domain::Title(number.parse()?),
                _ => return Err("invalid domain".into()),
            }
        };
        navigator.position.domain = domain;
        let saved = (
            navigator.position,
            navigator.machine.general,
            navigator.machine.system,
        );
        let [hi, lo] = pgc.to_be_bytes();
        // Project-owned LinkPGCN command invokes the full production transition.
        match navigator.activate([0x20, 4, 0, 0, 0, 0, hi, lo]) {
            Ok(route) => println!("transition={:?}", route.map(|r| r.position)),
            Err(error) => {
                let preserved = saved
                    == (
                        navigator.position,
                        navigator.machine.general,
                        navigator.machine.system,
                    );
                println!("transition_error={error} state_preserved={preserved}");
                if !preserved {
                    return Err("rejected transition changed player state".into());
                }
            }
        }
    }
    Ok(())
}
