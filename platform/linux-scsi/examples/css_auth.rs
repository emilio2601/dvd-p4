//! Read-only CSS exchange check. No key or media bytes are logged or saved.
#[cfg(target_os = "linux")]
#[path = "common/oracle.rs"]
mod oracle;
#[cfg(target_os = "linux")]
#[path = "common/players.rs"]
mod players;
#[cfg(target_os = "linux")]
use players::read_players;
#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    Err(std::io::Error::other("css_auth requires Linux SCSI passthrough").into())
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use dvd_p4_linux_scsi::LinuxScsiTransport;
    use dvd_p4_mmc::css::{self, Copyright, DiscStructure, KeyResponse, ReportKey};
    use dvd_p4_mmc::{DataDirection, DvdMmcDevice, MmcRequest, MmcTransport};
    use std::io;

    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .ok_or_else(|| io::Error::other("usage: css_auth DEVICE [PLAYER_KEY_FILE]"))?;
    let player_file = args.next();
    if args.next().is_some() {
        return Err(io::Error::other("usage: css_auth DEVICE [PLAYER_KEY_FILE]").into());
    }
    let players = player_file
        .map(read_players)
        .transpose()?
        .unwrap_or_default();
    let transport = LinuxScsiTransport::open(&path)?;
    let device =
        DvdMmcDevice::probe(transport).map_err(|e| io::Error::other(format!("probe: {e:?}")))?;
    let mut transport = device.into_inner();
    let mut copyright = [0; 8];
    let completion = transport.execute(
        MmcRequest::new(
            css::read_disc_structure(DiscStructure::Copyright, 0)
                .map_err(|e| io::Error::other(format!("copyright command: {e:?}")))?,
            DataDirection::FromDrive,
            8,
            5_000,
        ),
        &mut copyright,
    )?;
    if !completion.is_good() || completion.residual != 0 {
        return Err(io::Error::other(format!("copyright: {completion:?}")).into());
    }
    let copyright = Copyright::parse(&copyright)
        .map_err(|e| io::Error::other(format!("copyright response: {e:?}")))?;
    println!("copyright={copyright:?}");
    if copyright.protection != 1 {
        return Err(io::Error::other("the disc does not report CSS protection").into());
    }
    let mut region = [0; 8];
    let completion = transport.execute(
        MmcRequest::new(
            css::report_key(ReportKey::Rpc, 0, 0)
                .map_err(|e| io::Error::other(format!("RPC command: {e:?}")))?,
            DataDirection::FromDrive,
            8,
            5_000,
        ),
        &mut region,
    )?;
    if !completion.is_good() || completion.residual != 0 {
        return Err(io::Error::other(format!("RPC: {completion:?}")).into());
    }
    println!(
        "region={:?}",
        KeyResponse::parse(ReportKey::Rpc, &region)
            .map_err(|e| io::Error::other(format!("RPC response: {e:?}")))?
    );
    let mut transport = Audit {
        inner: transport,
        titles: 0,
    };
    let mut verified_disc = None;
    for round in 0..3 {
        let mut nonce = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        for value in &mut nonce {
            *value += round * 16;
        }
        verified_disc = css::with_session(&mut transport, &nonce, |_, _, _, block| {
            let disc = dvd_p4_css::unlock_disc_key(block, &players);
            if let Some(index) = players
                .iter()
                .position(|player| dvd_p4_css::unlock_disc_key(block, &[*player]).is_some())
            {
                println!("verified player-key file index={index}");
            }
            if !players.is_empty() && disc.is_none() {
                return Err(dvd_p4_mmc::MmcDeviceError::CssDiscKey);
            }
            Ok(disc)
        })
        .map_err(|e| io::Error::other(format!("authentication round {round}: {e:?}")))?;
        println!("authentication round {round}: exchange, disc-key read, ASF, release passed");
        if !players.is_empty() {
            println!("disc-key verification passed with supplied player-key file");
        }
    }
    if let Some(disc) = verified_disc {
        let oracle = std::env::var_os("DVD_P4_CSS_ORACLE_LIB")
            .map(|library| oracle::Oracle::open(&library, &path))
            .transpose()?;
        check_media(transport, disc, oracle.as_ref())?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
struct Audit {
    inner: dvd_p4_linux_scsi::LinuxScsiTransport,
    titles: usize,
}

#[cfg(target_os = "linux")]
impl dvd_p4_mmc::MmcTransport for Audit {
    type Error = dvd_p4_linux_scsi::LinuxScsiError;

    fn execute(
        &mut self,
        request: dvd_p4_mmc::MmcRequest,
        data: &mut [u8],
    ) -> Result<dvd_p4_mmc::MmcCompletion, Self::Error> {
        let cdb = request.cdb.as_bytes();
        let completion = self.inner.execute(request, data)?;
        if cdb[0] == 0xa4 && cdb[10] & 63 == 4 {
            self.titles += 1;
        }
        println!(
            "command={:#04x} format={} good={} residual={} sense={:?}",
            cdb[0],
            match cdb[0] {
                0xad => cdb[7],
                0xa3 | 0xa4 => cdb[10] & 63,
                _ => 0,
            },
            completion.is_good(),
            completion.residual,
            completion.sense.additional_sense()
        );
        Ok(completion)
    }
}

#[cfg(target_os = "linux")]
fn check_media(
    transport: Audit,
    disc: dvd_p4_css::Key,
    oracle: Option<&oracle::Oracle>,
) -> Result<(), Box<dyn std::error::Error>> {
    use dvd_p4_media_io::BlockDevice;
    use dvd_p4_mpeg_ps::{ProgramStreamParser, Status};
    use std::io;
    let mut device = dvd_p4_mmc::DvdMmcDevice::probe(transport)
        .map_err(|e| io::Error::other(format!("media probe: {e:?}")))?;
    let mut digits = String::new();
    for value in disc {
        use std::fmt::Write;
        write!(digits, "{value:02x}")?;
    }
    device
        .configure_css("", Some(&digits), None)
        .map_err(|e| io::Error::other(format!("media configuration: {e:?}")))?;
    let mut volume = dvd_p4_udf::UdfReader::mount(device)
        .map_err(|e| io::Error::other(format!("UDF mount: {e:?}")))?;
    let mut files = Vec::new();
    let names = ["VIDEO_TS.VOB".to_owned(), "VTS_01_0.VOB".to_owned()]
        .into_iter()
        .chain((1..=99).map(|title| format!("VTS_{title:02}_1.VOB")));
    let mut titles = 0;
    for name in names {
        match volume.find(&["VIDEO_TS", &name]) {
            Ok(file) if file.extent_blocks() >= 16 => {
                if name.ends_with("_1.VOB") {
                    titles += 1;
                }
                files.push((name, file));
                if titles == 3 {
                    break;
                }
            }
            Ok(_) | Err(dvd_p4_udf::UdfError::NotFound) => {}
            Err(e) => return Err(io::Error::other(format!("UDF file: {e:?}")).into()),
        }
    }
    let mut device = volume.into_inner();
    if files.is_empty() {
        return Err(io::Error::other("no supported VOB extent found for media check").into());
    }
    let mut events = 0;
    let mut sectors = 0;
    for (name, file) in files {
        // Initial read, forward seek with 16 sectors of pre-roll, and backward seek.
        for offset in [
            0,
            (file.extent_blocks() / 2).min(file.extent_blocks() - 16),
            0,
        ] {
            let first = u64::from(file.first_lba.0) + u64::from(offset);
            let mut data = vec![0; 16 * 2048];
            device
                .read_exact_blocks(first, &mut data)
                .map_err(|e| io::Error::other(format!("media read {name} {first}: {e:?}")))?;
            if let Some(oracle) = oracle {
                oracle.compare(first, &data)?;
            }
            let mut scratch = vec![0; dvd_p4_mpeg_ps::MAX_UNIT_BYTES];
            let mut parser = ProgramStreamParser::new(&mut scratch);
            let mut remaining = data.as_slice();
            while !remaining.is_empty() {
                let progress = parser.push(remaining);
                remaining = &remaining[progress.consumed..];
                match progress.status {
                    Status::Event(_) => events += 1,
                    Status::NeedInput if remaining.is_empty() => break,
                    Status::NeedInput => {
                        return Err(io::Error::other("demux made no progress").into());
                    }
                    Status::Error(e) => {
                        return Err(io::Error::other(format!("demux {name} {first}: {e:?}")).into());
                    }
                }
            }
            sectors += 16;
            println!("media {name} lba={first}: 16 sectors decrypted before demux");
        }
    }
    let title_requests = device.transport_mut().titles;
    if title_requests == 0 {
        return Err(io::Error::other("media check did not encounter encrypted sectors").into());
    }
    println!(
        "media passed: sectors={sectors} demux_events={events} title_requests={title_requests}"
    );
    if oracle.is_some() {
        println!("all decrypted sectors matched the binary oracle in memory");
    }
    Ok(())
}
