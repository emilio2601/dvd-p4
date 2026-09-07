use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::Path;

use dvd_p4_mmc::{DataDirection, MAX_SENSE_LEN, MmcCompletion, MmcRequest, MmcTransport};

use crate::uapi::{BSG_PROTOCOL_SCSI, BSG_SUB_PROTOCOL_SCSI_CMD, SG_IO_V4_GUARD, SgIoV4, sg_io};
use crate::{LinuxScsiError, RawCompletion, portable_completion, validate_request};

/// Synchronous Linux BSG v4 transport backed by one `/dev/bsg/*` descriptor.
#[derive(Debug)]
pub struct BsgTransport {
    file: File,
}

impl BsgTransport {
    /// Opens a BSG device for raw SCSI commands.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from opening the device. Deployments
    /// should grant access through a device-specific udev rule rather than run
    /// the host companion as root.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LinuxScsiError> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(Self { file })
    }
}

impl MmcTransport for BsgTransport {
    type Error = LinuxScsiError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        validate_request(request, data.len())?;

        let cdb = request.cdb.as_bytes();
        let mut sense = [0_u8; MAX_SENSE_LEN];
        let max_response_len =
            u32::try_from(sense.len()).expect("portable sense bound fits the Linux UAPI");
        let mut header = SgIoV4 {
            guard: SG_IO_V4_GUARD,
            protocol: BSG_PROTOCOL_SCSI,
            subprotocol: BSG_SUB_PROTOCOL_SCSI_CMD,
            request_len: u32::from(request.cdb.len()),
            request: pointer_value(cdb.as_ptr()),
            max_response_len,
            response: pointer_value(sense.as_mut_ptr()),
            timeout: request.timeout_ms,
            ..SgIoV4::default()
        };

        match request.direction {
            DataDirection::None => {}
            DataDirection::FromDrive => {
                header.din_xfer_len = request.transfer_len;
                header.din_xferp = pointer_value(data.as_mut_ptr());
            }
            DataDirection::ToDrive => {
                header.dout_xfer_len = request.transfer_len;
                header.dout_xferp = pointer_value(data.as_ptr());
            }
        }

        sg_io(self.file.as_raw_fd(), &mut header)?;

        let response_len = usize::try_from(header.response_len).map_err(|_| {
            LinuxScsiError::KernelFieldOutOfRange {
                field: "response_len",
                value: header.response_len,
            }
        })?;
        let response = sense
            .get(..response_len)
            .ok_or(LinuxScsiError::KernelFieldOutOfRange {
                field: "response_len",
                value: header.response_len,
            })?;
        let residual = match request.direction {
            DataDirection::None => 0,
            DataDirection::FromDrive => header.din_resid,
            DataDirection::ToDrive => header.dout_resid,
        };

        portable_completion(
            request,
            RawCompletion {
                device_status: header.device_status,
                transport_status: header.transport_status,
                driver_status: header.driver_status,
                duration_ms: header.duration,
                response,
                residual,
            },
        )
    }
}

fn pointer_value<T>(pointer: *const T) -> u64 {
    u64::try_from(pointer.addr()).expect("Linux userspace pointers fit the BSG u64 field")
}
