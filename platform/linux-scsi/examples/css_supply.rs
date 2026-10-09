//! Verifies a supplied title-key interval against a prebuilt binary oracle.
//! All sector bytes stay in memory. Only a private key interval file is written.
#[cfg(target_os = "linux")]
#[path = "common/oracle.rs"]
mod oracle;
#[cfg(target_os = "linux")]
#[path = "common/players.rs"]
mod players;

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    Err(std::io::Error::other("css_supply requires Linux SCSI passthrough").into())
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use dvd_p4_linux_scsi::LinuxScsiTransport;
    use dvd_p4_mmc::{DvdMmcDevice, MmcDeviceError, css};
    use std::{io, io::Write, os::unix::fs::OpenOptionsExt};
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 4 {
        return Err(
            io::Error::other("usage: css_supply DEVICE PLAYER_KEY_FILE VOB_NAME OUTPUT").into(),
        );
    }
    let library = std::env::var_os("DVD_P4_CSS_ORACLE_LIB")
        .ok_or_else(|| io::Error::other("DVD_P4_CSS_ORACLE_LIB is required"))?;
    if std::env::var("DVDCSS_CACHE").as_deref() != Ok("off") {
        return Err(io::Error::other("set DVDCSS_CACHE=off for the binary oracle").into());
    }
    let players = players::read_players(args[1].clone())?;
    let name = args[2]
        .to_str()
        .filter(|s| {
            std::path::Path::new(s)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("VOB"))
                && !s.contains('/')
        })
        .ok_or_else(|| io::Error::other("VOB_NAME must name one VIDEO_TS VOB file"))?;
    let device = DvdMmcDevice::probe(LinuxScsiTransport::open(&args[0])?).map_err(failure)?;
    let mut volume = dvd_p4_udf::UdfReader::mount(device).map_err(failure)?;
    let file = volume.find(&["VIDEO_TS", name]).map_err(failure)?;
    let first = file.first_lba.0;
    let blocks = file.extent_blocks();
    if blocks == 0 {
        return Err(io::Error::other("VOB extent is empty").into());
    }
    let mut transport = volume.into_inner().into_inner();
    let nonce = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    let disc = css::with_session(&mut transport, &nonce, |_, _, _, block| {
        dvd_p4_css::unlock_disc_key(block, &players).ok_or(MmcDeviceError::CssDiscKey)
    })
    .map_err(failure)?;
    let reference = oracle::Oracle::open(&library, &args[0])?;
    let (key, encrypted) = verify(&mut transport, &reference, &nonce, disc, first, blocks)?;
    // Create only after the complete interval passes. Never replace a key file.
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&args[3])?;
    let mut digits = String::new();
    for byte in key {
        use std::fmt::Write;
        write!(digits, "{byte:02x}")?;
    }
    writeln!(
        output,
        "{first}-{}:{digits}",
        u64::from(first) + u64::from(blocks)
    )?;
    println!("verified {blocks} sectors ({encrypted} encrypted); private interval file written");
    Ok(())
}

#[cfg(target_os = "linux")]
fn failure(error: impl std::fmt::Debug) -> std::io::Error {
    std::io::Error::other(format!("CSS interval verification: {error:?}"))
}

#[cfg(target_os = "linux")]
fn verify(
    transport: &mut dvd_p4_linux_scsi::LinuxScsiTransport,
    reference: &oracle::Oracle,
    nonce: &[u8; 10],
    disc: dvd_p4_css::Key,
    first: u32,
    blocks: u32,
) -> std::io::Result<(dvd_p4_css::Key, u32)> {
    use dvd_p4_mmc::{DataDirection, MmcRequest, MmcTransport, commands, css};
    let mut key = None;
    let mut encrypted = 0;
    let mut buffer = vec![0; 32 * 2048];
    for offset in (0..blocks).step_by(32) {
        let count = (blocks - offset).min(32);
        let address = first
            .checked_add(offset)
            .ok_or_else(|| std::io::Error::other("sector address overflow"))?;
        let length = count * 2048;
        let data = &mut buffer[..usize::try_from(length).map_err(failure)?];
        let completion = transport
            .execute(
                MmcRequest::new(
                    commands::read_12(address, count),
                    DataDirection::FromDrive,
                    length,
                    30_000,
                ),
                data,
            )
            .map_err(failure)?;
        if !completion.is_good() || completion.residual != 0 {
            return Err(failure(completion));
        }
        for (index, sector) in data.as_chunks_mut::<2048>().0.iter_mut().enumerate() {
            if dvd_p4_css::is_scrambled(sector) {
                let title = if let Some(value) = key {
                    value
                } else {
                    let value = css::with_title_session(
                        transport,
                        nonce,
                        disc,
                        address + u32::try_from(index).map_err(failure)?,
                    )
                    .map_err(failure)?;
                    key = Some(value);
                    value
                };
                dvd_p4_css::descramble(sector, title);
                encrypted += 1;
            }
        }
        // Compare every sector. A mismatch leaves no supplied interval file.
        reference.compare(u64::from(address), data)?;
    }
    key.map(|key| (key, encrypted))
        .ok_or_else(|| std::io::Error::other("extent has no encrypted sectors"))
}
