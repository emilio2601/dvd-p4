//! Optional read-only optical-drive CSS check. Never saves decoded sectors.
use dvd_p4_host::drive::DriveSpec;
use dvd_p4_media_io::BlockDevice;
use dvd_p4_mmc::DvdMmcDevice;
use std::{error::Error, ffi::OsStr, io, time::Instant};
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        return Err(io::Error::other("usage: css_hardware DEVICE FIRST_LBA SECTORS").into());
    }
    let source = DriveSpec::parse(OsStr::new(&args[1])).map_err(io::Error::other)?;
    let mut drive = DvdMmcDevice::probe(source.open()?)
        .map_err(|e| io::Error::other(format!("probe: {e:?}")))?;
    drive
        .configure_css(
            &std::env::var("DVD_P4_CSS_TITLE_KEYS").unwrap_or_default(),
            std::env::var("DVD_P4_CSS_DISC_KEY").ok().as_deref(),
            std::env::var("DVD_P4_CSS_PLAYER_KEY").ok().as_deref(),
        )
        .map_err(|e| io::Error::other(format!("CSS configuration: {e:?}")))?;
    let first: u64 = args[2].parse()?;
    let sectors: u32 = args[3].parse()?;
    if sectors == 0 || sectors > 4096 {
        return Err(io::Error::other("SECTORS must be 1..4096").into());
    }
    let started = Instant::now();
    let mut buffer = [0; 2048];
    for address in first
        ..first
            .checked_add(u64::from(sectors))
            .ok_or_else(|| io::Error::other("LBA overflow"))?
    {
        drive
            .read_exact_blocks(address, &mut buffer)
            .map_err(|e| io::Error::other(format!("read {address}: {e:?}")))?;
        if dvd_p4_css::is_scrambled(&buffer) {
            return Err(io::Error::other("scrambled output").into());
        }
    }
    println!(
        "CSS checked sectors={sectors} elapsed={:?}",
        started.elapsed()
    );
    Ok(())
}
