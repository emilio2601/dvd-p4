use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use dvd_p4_mmc::{DataDirection, MAX_SENSE_LEN, MmcCompletion, MmcRequest, MmcTransport};

use crate::uapi::{
    SG_DXFER_FROM_DEV, SG_DXFER_NONE, SG_DXFER_TO_DEV, SG_IO_V3_GUARD, SgIoHdr, sg_io_v3,
};
use crate::{LinuxScsiError, RawCompletion, portable_completion, validate_request};

/// Synchronous Linux SG v3 transport for `/dev/sg*` and optical `/dev/sr*`.
#[derive(Debug)]
pub struct SgTransport {
    file: File,
}

impl SgTransport {
    /// Opens an SG-compatible character or optical block device.
    ///
    /// The descriptor is read-only and non-blocking. The cdrom layer refuses a
    /// write-mode open of read-only media and blocks an ordinary open on an
    /// empty tray, while `SG_IO` accepts every read-safe MMC command from a
    /// read-only descriptor.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from opening the device.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LinuxScsiError> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        Ok(Self { file })
    }
}

impl MmcTransport for SgTransport {
    type Error = LinuxScsiError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        validate_request(request, data.len())?;

        let cdb = request.cdb.as_bytes();
        let mut sense = [0_u8; MAX_SENSE_LEN];
        let mut header = SgIoHdr {
            interface_id: SG_IO_V3_GUARD,
            dxfer_direction: match request.direction {
                DataDirection::None => SG_DXFER_NONE,
                DataDirection::FromDrive => SG_DXFER_FROM_DEV,
                DataDirection::ToDrive => SG_DXFER_TO_DEV,
            },
            cmd_len: request.cdb.len(),
            max_sense_len: u8::try_from(sense.len())
                .expect("portable sense bound fits the SG v3 UAPI"),
            dxfer_len: request.transfer_len,
            dxferp: if data.is_empty() {
                core::ptr::null_mut()
            } else {
                data.as_mut_ptr().cast()
            },
            cmdp: cdb.as_ptr().cast_mut(),
            sensep: sense.as_mut_ptr(),
            timeout: request.timeout_ms,
            ..SgIoHdr::default()
        };

        sg_io_v3(self.file.as_raw_fd(), &mut header)?;

        let response = sense.get(..usize::from(header.sense_len_written)).ok_or(
            LinuxScsiError::KernelFieldOutOfRange {
                field: "sense_len_written",
                value: u32::from(header.sense_len_written),
            },
        )?;
        portable_completion(
            request,
            RawCompletion {
                device_status: u32::from(header.status),
                transport_status: u32::from(header.host_status),
                driver_status: u32::from(header.driver_status),
                duration_ms: header.duration,
                response,
                residual: header.residual,
            },
        )
    }
}
