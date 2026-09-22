use dvd_p4_host::drive::DriveSpec;
use dvd_p4_mmc::{DataDirection, InquiryData, MmcRequest, MmcTransport, commands};
use std::error::Error;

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

fn escaped_ascii(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim()
        .chars()
        .flat_map(char::escape_default)
        .collect()
}
