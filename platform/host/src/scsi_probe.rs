use std::error::Error;
use std::fmt;
use std::io;

use dvd_p4_host::drive::DriveSpec;
use dvd_p4_media_io::BlockDevice;
use dvd_p4_mmc::{
    DataDirection, DvdMmcDevice, InquiryData, MmcDeviceError, MmcRequest, MmcTransport, commands,
};

const INQUIRY_LEN: usize = 36;
const INQUIRY_TRANSFER_LEN: u32 = 36;
const COMMAND_TIMEOUT_MS: u32 = 10_000;

pub(crate) fn probe_drive(spec: &DriveSpec) -> Result<(), Box<dyn Error>> {
    let mut transport = spec.open()?;
    let mut data = [0_u8; INQUIRY_LEN];
    let completion = transport.execute(
        MmcRequest::new(
            commands::inquiry(),
            DataDirection::FromDrive,
            INQUIRY_TRANSFER_LEN,
            COMMAND_TIMEOUT_MS,
        ),
        &mut data,
    )?;
    if !completion.is_good() {
        return Err(format!(
            "INQUIRY failed: scsi={} host={} driver={} sense={:02x?}",
            completion.scsi_status,
            completion.host_status,
            completion.driver_status,
            completion.sense.as_bytes()
        )
        .into());
    }
    if completion.residual != 0 {
        return Err(format!(
            "INQUIRY returned a residual of {} bytes",
            completion.residual
        )
        .into());
    }

    let inquiry = InquiryData::parse(&data)
        .map_err(|length| format!("INQUIRY returned {length} bytes; expected {INQUIRY_LEN}"))?;
    println!("device={spec}");
    println!("transport={}", transport.description());
    println!("peripheral_type={}", inquiry.peripheral_device_type);
    println!("removable={}", inquiry.removable);
    println!("vendor={}", escaped_ascii(&data[8..16]));
    println!("product={}", escaped_ascii(&data[16..32]));
    println!("revision={}", escaped_ascii(&data[32..36]));
    println!("duration_ms={}", completion.duration_ms);
    Ok(())
}

pub(crate) fn trace_drive(spec: &DriveSpec) -> Result<(), Box<dyn Error>> {
    let transport = spec.open()?;
    let description = transport.description();
    let mut drive = DvdMmcDevice::probe(transport).map_err(debug_error)?;
    let blocks = drive.block_count().ok_or("drive did not report capacity")?;
    println!("device={spec}");
    println!("transport={description}");
    println!("block_size={}", drive.block_size());
    println!("block_count={blocks}");
    trace_sector(&mut drive, 0)?;
    if blocks > 256 {
        trace_sector(&mut drive, 256)?;
    }
    Ok(())
}

fn trace_sector<E: fmt::Debug>(
    drive: &mut impl BlockDevice<Error = MmcDeviceError<E>>,
    lba: u64,
) -> Result<(), Box<dyn Error>> {
    let mut sector = [0_u8; 2_048];
    drive
        .read_exact_blocks(lba, &mut sector)
        .map_err(debug_error)?;
    println!(
        "lba={lba} bytes={} fnv1a64={:#018x} prefix={:02x?}",
        sector.len(),
        fnv1a64(&sector),
        &sector[..16]
    );
    Ok(())
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut digest = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        digest = (digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    digest
}

fn debug_error(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{error:?}"))
}

fn escaped_ascii(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim()
        .chars()
        .flat_map(char::escape_default)
        .collect()
}
