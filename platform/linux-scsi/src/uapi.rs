#![allow(unsafe_code)]

use std::io;
use std::mem::offset_of;
use std::os::fd::RawFd;

pub(crate) const SG_IO: libc::Ioctl = 0x2285;
pub(crate) const SG_IO_V4_GUARD: i32 = 0x51;
pub(crate) const BSG_PROTOCOL_SCSI: u32 = 0;
pub(crate) const BSG_SUB_PROTOCOL_SCSI_CMD: u32 = 0;
pub(crate) const SG_IO_V3_GUARD: i32 = 0x53;
pub(crate) const SG_DXFER_NONE: i32 = -1;
pub(crate) const SG_DXFER_TO_DEV: i32 = -2;
pub(crate) const SG_DXFER_FROM_DEV: i32 = -3;

/// Linux 6.18 `include/uapi/scsi/sg.h`, `struct sg_io_hdr`.
#[derive(Debug)]
#[repr(C)]
pub(crate) struct SgIoHdr {
    pub(crate) interface_id: libc::c_int,
    pub(crate) dxfer_direction: libc::c_int,
    pub(crate) cmd_len: u8,
    pub(crate) max_sense_len: u8,
    pub(crate) iovec_count: u16,
    pub(crate) dxfer_len: u32,
    pub(crate) dxferp: *mut libc::c_void,
    pub(crate) cmdp: *mut u8,
    pub(crate) sensep: *mut u8,
    pub(crate) timeout: u32,
    pub(crate) flags: u32,
    pub(crate) pack_id: libc::c_int,
    pub(crate) user_pointer: *mut libc::c_void,
    pub(crate) status: u8,
    pub(crate) masked_status: u8,
    pub(crate) message_status: u8,
    pub(crate) sense_len_written: u8,
    pub(crate) host_status: u16,
    pub(crate) driver_status: u16,
    pub(crate) residual: libc::c_int,
    pub(crate) duration: u32,
    pub(crate) info: u32,
}

impl Default for SgIoHdr {
    fn default() -> Self {
        Self {
            interface_id: 0,
            dxfer_direction: 0,
            cmd_len: 0,
            max_sense_len: 0,
            iovec_count: 0,
            dxfer_len: 0,
            dxferp: core::ptr::null_mut(),
            cmdp: core::ptr::null_mut(),
            sensep: core::ptr::null_mut(),
            timeout: 0,
            flags: 0,
            pack_id: 0,
            user_pointer: core::ptr::null_mut(),
            status: 0,
            masked_status: 0,
            message_status: 0,
            sense_len_written: 0,
            host_status: 0,
            driver_status: 0,
            residual: 0,
            duration: 0,
            info: 0,
        }
    }
}

/// Linux 6.18 `include/uapi/linux/bsg.h`, `struct sg_io_v4`.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub(crate) struct SgIoV4 {
    pub(crate) guard: i32,
    pub(crate) protocol: u32,
    pub(crate) subprotocol: u32,
    pub(crate) request_len: u32,
    pub(crate) request: u64,
    pub(crate) request_tag: u64,
    pub(crate) request_attr: u32,
    pub(crate) request_priority: u32,
    pub(crate) request_extra: u32,
    pub(crate) max_response_len: u32,
    pub(crate) response: u64,
    pub(crate) dout_iovec_count: u32,
    pub(crate) dout_xfer_len: u32,
    pub(crate) din_iovec_count: u32,
    pub(crate) din_xfer_len: u32,
    pub(crate) dout_xferp: u64,
    pub(crate) din_xferp: u64,
    pub(crate) timeout: u32,
    pub(crate) flags: u32,
    pub(crate) usr_ptr: u64,
    pub(crate) spare_in: u32,
    pub(crate) driver_status: u32,
    pub(crate) transport_status: u32,
    pub(crate) device_status: u32,
    pub(crate) retry_delay: u32,
    pub(crate) info: u32,
    pub(crate) duration: u32,
    pub(crate) response_len: u32,
    pub(crate) din_resid: i32,
    pub(crate) dout_resid: i32,
    pub(crate) generated_tag: u64,
    pub(crate) spare_out: u32,
    pub(crate) padding: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SgIoHdr>() == 88);
    assert!(offset_of!(SgIoHdr, dxferp) == 16);
    assert!(offset_of!(SgIoHdr, cmdp) == 24);
    assert!(offset_of!(SgIoHdr, sensep) == 32);
    assert!(offset_of!(SgIoHdr, timeout) == 40);
    assert!(offset_of!(SgIoHdr, user_pointer) == 56);
    assert!(offset_of!(SgIoHdr, status) == 64);
    assert!(offset_of!(SgIoHdr, residual) == 72);
    assert!(offset_of!(SgIoHdr, info) == 80);

    assert!(size_of::<SgIoV4>() == 160);
    assert!(offset_of!(SgIoV4, request) == 16);
    assert!(offset_of!(SgIoV4, response) == 48);
    assert!(offset_of!(SgIoV4, dout_xferp) == 72);
    assert!(offset_of!(SgIoV4, din_xferp) == 80);
    assert!(offset_of!(SgIoV4, usr_ptr) == 96);
    assert!(offset_of!(SgIoV4, driver_status) == 108);
    assert!(offset_of!(SgIoV4, response_len) == 132);
    assert!(offset_of!(SgIoV4, din_resid) == 136);
    assert!(offset_of!(SgIoV4, generated_tag) == 144);
};

pub(crate) fn sg_io(file: RawFd, header: &mut SgIoV4) -> io::Result<()> {
    // SAFETY: `header` uses the Linux UAPI `repr(C)` layout asserted above.
    // Every pointer stored in it refers to a live caller-owned buffer for this
    // synchronous ioctl, and the corresponding lengths are bounded by those
    // buffers before this function is called.
    let result = unsafe { libc::ioctl(file, SG_IO, header) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn sg_io_v3(file: RawFd, header: &mut SgIoHdr) -> io::Result<()> {
    // SAFETY: `header` uses the Linux UAPI `repr(C)` layout asserted above.
    // Every pointer stored in it refers to a live caller-owned buffer for this
    // synchronous ioctl, and the corresponding lengths are bounded by those
    // buffers before this function is called.
    let result = unsafe { libc::ioctl(file, SG_IO, header) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
