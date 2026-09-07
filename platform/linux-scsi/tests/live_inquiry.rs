#![cfg(target_os = "linux")]

use dvd_p4_linux_scsi::{LinuxScsiAbi, LinuxScsiTransport};
use dvd_p4_mmc::{DataDirection, InquiryData, MmcRequest, MmcTransport, commands};

#[test]
#[ignore = "requires DVD_P4_SCSI_DEVICE and a real Linux SCSI device"]
fn forced_abi_inquiry() {
    let path = std::env::var_os("DVD_P4_SCSI_DEVICE")
        .expect("DVD_P4_SCSI_DEVICE must name a real SCSI device");
    let abi = match std::env::var("DVD_P4_SCSI_ABI").as_deref() {
        Ok("bsg-v4") => LinuxScsiAbi::BsgV4,
        Ok("sg-v3") => LinuxScsiAbi::SgV3,
        _ => panic!("DVD_P4_SCSI_ABI must be bsg-v4 or sg-v3"),
    };
    let mut transport = LinuxScsiTransport::open_with_abi(path, abi).expect("open SCSI device");
    assert_eq!(transport.abi(), abi);

    let mut data = [0_u8; 36];
    let completion = transport
        .execute(
            MmcRequest::new(commands::inquiry(), DataDirection::FromDrive, 36, 10_000),
            &mut data,
        )
        .expect("execute INQUIRY");
    assert!(completion.is_good(), "completion={completion:?}");
    assert_eq!(completion.residual, 0);
    let inquiry = InquiryData::parse(&data).expect("parse standard inquiry");
    assert_eq!(inquiry.peripheral_device_type, 5);
    assert!(inquiry.removable);
}
