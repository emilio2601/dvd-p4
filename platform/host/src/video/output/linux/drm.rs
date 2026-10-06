//! Linux v6.12 UAPI: `drm_mode.h`, `drm_mode_get_connector`;
//! `drm.h`, `DRM_IOCTL_MODE_GETCONNECTOR`. This query does not set a mode.
#![allow(unsafe_code)]

use std::{
    fs::{self, File},
    io,
    os::fd::AsRawFd,
};

pub(super) const COMPOSITE: u32 = 5;

#[repr(C)]
#[derive(Default)]
struct GetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

const _: () = {
    assert!(size_of::<GetConnector>() == 80);
    assert!(std::mem::offset_of!(GetConnector, connector_id) == 48);
    assert!(std::mem::offset_of!(GetConnector, connector_type) == 52);
};

pub(super) fn connector_type(id: u32) -> io::Result<Option<u32>> {
    // Connector IDs are local to a DRM device. Resolve the ID through sysfs.
    // If more than one device contains this ID, do not select an arbitrary one.
    let mut card = None;
    for entry in fs::read_dir("/sys/class/drm")? {
        let entry = entry?;
        let path = entry.path();
        let Ok(value) = fs::read_to_string(path.join("connector_id")) else {
            continue;
        };
        if value.trim().parse::<u32>() != Ok(id) {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some((device, _)) = name.split_once('-') else {
            continue;
        };
        let Some(number) = device.strip_prefix("card") else {
            continue;
        };
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if card.replace(device.to_owned()).is_some() {
            return Err(io::Error::other(
                "connector ID is ambiguous across DRM devices",
            ));
        }
    }
    let Some(card) = card else {
        return Ok(None);
    };
    let file = File::open(format!("/dev/dri/{card}"))?;
    // One 68-byte drm_mode_modeinfo prevents a forced connector probe.
    // The other arrays have zero capacity and null pointers.
    let mut mode = [0_u32; 17];
    let mut connector = GetConnector {
        modes_ptr: mode.as_mut_ptr() as usize as u64,
        count_modes: 1,
        connector_id: id,
        ..GetConnector::default()
    };
    let request = libc::_IOWR::<GetConnector>(u32::from(b'd'), 0xA7);
    // SAFETY: Both structures are initialized and have the UAPI layout.
    // The mode buffer remains live for the ioctl. Its capacity is one.
    // All remaining array capacities are zero, so no other pointers are used.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, &raw mut connector) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((connector.connector_type != 0).then_some(connector.connector_type))
}
