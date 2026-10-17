//! Read-only NAV field diagnosis. No media, key bytes, or command bytes are saved.
//! Sources: `docs/DVD_AUDIT.md`, `SourceForge` `DVDInfo` PCI/HLI packet layout.
use dvd_p4_dvd_menu::nav::Nav;
use dvd_p4_dvd_menu::vm::Machine;
use dvd_p4_host::drive::DriveSpec;
use dvd_p4_mmc::DvdMmcDevice;
use dvd_p4_udf::UdfReader;
use std::{collections::BTreeMap, error::Error, ffi::OsStr, io};

fn invalid(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("NAV diagnosis: {error:?}"))
}
fn print_selection(nav: &Nav) {
    for number in 1..=nav.highlights.count {
        let command = nav
            .highlights
            .button(number)
            .expect("checked button")
            .command;
        if command[0] >> 5 == 2 && command[0] & 15 == 1 {
            println!(
                "button={number} SetSTN direct={} audio_flag={} audio_operand={} subtitle_flag={} subtitle_operand={} angle_flag={} angle_operand={} link={}",
                command[0] & 16 != 0,
                command[3] & 128 != 0,
                command[3] & 127,
                command[4] & 128 != 0,
                command[4] & 127,
                command[5] & 128 != 0,
                command[5] & 127,
                command[1] & 15
            );
        }
    }
}
/// Reads fields directly so an unsupported production parser does not hide them.
/// PCI/HLI fields: `DVDInfo` `pci_pkt.html`, `BTN_IT` and `btn_md`.
/// VM output is a private default-register probe, not authored route execution.
fn print_button_tables(pci: &[u8]) {
    let word = |at| u16::from_be_bytes([pci[at], pci[at + 1]]);
    let groups = usize::from((word(0x6e) >> 12) & 3);
    let count = usize::from(pci[0x71] & 63);
    let status = pci[0x61] & 3;
    if status == 0 || groups == 0 || count > 36 / groups {
        return;
    }
    println!("button_tables probe=default-registers numeric_candidate=offset+local-id");
    for group in 0..groups {
        for index in 0..count {
            let at = 0x8e + (group * (36 / groups) + index) * 18;
            let command: [u8; 8] = pci[at + 10..at + 18].try_into().expect("fixed PCI");
            let mut machine = Machine::default();
            let local = index + 1;
            machine.system[8] = u16::try_from(local).expect("at most 36") << 10;
            let action = machine.execute(command);
            let changed: Vec<_> = machine
                .general
                .iter()
                .enumerate()
                .filter(|&(_, &value)| value != 0)
                .collect();
            let candidate =
                (local <= usize::from(pci[0x72] & 63)).then_some(usize::from(pci[0x70]) + local);
            println!(
                "group={} local={local} numeric_candidate={candidate:?} rect={},{},{},{} neighbours={:?} conditional={} action={action:?} gprm_nonzero={changed:?}",
                group + 1,
                word(at) >> 4 & 1023,
                word(at + 1) & 1023,
                word(at + 3) >> 4 & 1023,
                word(at + 4) & 1023,
                [
                    pci[at + 6] & 63,
                    pci[at + 7] & 63,
                    pci[at + 8] & 63,
                    pci[at + 9] & 63
                ],
                command[1] & 0x70 != 0,
            );
        }
    }
}
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        return Err("usage: nav_diagnose DEVICE VOB_NAME FIRST_FILE_BLOCK BLOCKS".into());
    }
    let name = &args[1];
    let scope = if name == "VIDEO_TS.VOB" {
        0
    } else {
        name.strip_prefix("VTS_")
            .and_then(|tail| tail.get(..2))
            .and_then(|digits| digits.parse::<u8>().ok())
            .filter(|number| (1..=99).contains(number))
            .ok_or("invalid VOB name")?
    };
    if name.contains('/')
        || !std::path::Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("VOB"))
    {
        return Err("VOB_NAME must be one VIDEO_TS VOB file".into());
    }
    let first: u32 = args[2].parse()?;
    let count: u32 = args[3].parse()?;
    if !(1..=8192).contains(&count) {
        return Err("BLOCKS must be in 1..=8192".into());
    }
    let source = DriveSpec::parse(OsStr::new(&args[0]))?;
    let mut drive = DvdMmcDevice::probe(source.open()?).map_err(invalid)?;
    drive
        .configure_css(
            &std::env::var("DVD_P4_CSS_TITLE_KEYS").unwrap_or_default(),
            std::env::var("DVD_P4_CSS_DISC_KEY").ok().as_deref(),
            std::env::var("DVD_P4_CSS_PLAYER_KEY").ok().as_deref(),
        )
        .map_err(invalid)?;
    let mut udf = UdfReader::mount(drive).map_err(invalid)?;
    let file = udf.find(&["VIDEO_TS", name]).map_err(invalid)?;
    let end = first
        .checked_add(count)
        .filter(|&end| u64::from(end) * 2048 <= file.information_length)
        .ok_or("scan exceeds significant VOB extent")?;
    let lba = u64::from(file.first_lba.0);
    udf.device_mut()
        .set_css_scope(scope, &[(lba, lba + u64::from(file.extent_blocks()))])
        .map_err(invalid)?;
    let mut shapes = BTreeMap::<String, u64>::new();
    let mut sector = [0; 2048];
    for block in first..end {
        udf.read_file_blocks(file, block, &mut sector)
            .map_err(invalid)?;
        if sector[0x26..0x2d] != [0, 0, 1, 0xbf, 3, 0xd4, 0] {
            continue;
        }
        let pci = &sector[0x2d..0x400];
        if let Ok(Some(nav)) = Nav::sector(&sector) {
            println!(
                "NAV block={block} start={} end={} single_reference_end={:?}",
                nav.start, nav.end, nav.single_reference_end
            );
        }
        let mode = u16::from_be_bytes([pci[0x6e], pci[0x6f]]);
        let shape = format!(
            "status={} btn_sn={} btn_ns={} numeric_count={} groups={} types={:?} forced_select={} forced_action={} result={:?}",
            pci[0x61] & 3,
            pci[0x70],
            pci[0x71] & 63,
            pci[0x72] & 63,
            (mode >> 12) & 3,
            [(mode >> 8) & 7, (mode >> 4) & 7, mode & 7],
            pci[0x74] & 63,
            pci[0x75] & 63,
            Nav::sector(&sector).map(|nav| nav.map(|nav| (
                nav.vob,
                nav.cell,
                nav.highlights.count
            )))
        );
        let seen = shapes.entry(shape.clone()).or_default();
        if *seen == 0 {
            println!(
                "{name} block={block} lba={} {shape}",
                lba + u64::from(block)
            );
            print_button_tables(pci);
        }
        if *seen == 0
            && let Ok(Some(nav)) = Nav::sector(&sector)
        {
            print_selection(&nav);
        }
        *seen += 1;
    }
    for (shape, count) in shapes {
        println!("count={count} {shape}");
    }
    Ok(())
}
