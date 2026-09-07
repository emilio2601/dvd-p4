#![doc = "Linux SCSI passthrough backends for the host companion."]

use core::fmt;
use std::io;

use dvd_p4_mmc::DataDirection;
#[cfg(any(target_os = "linux", test))]
use dvd_p4_mmc::{MmcCompletion, MmcRequest, SenseData};

#[cfg(target_os = "linux")]
mod bsg;
#[cfg(target_os = "linux")]
mod sg;
#[cfg(target_os = "linux")]
mod transport;
#[cfg(target_os = "linux")]
mod uapi;

#[cfg(target_os = "linux")]
pub use bsg::BsgTransport;
#[cfg(target_os = "linux")]
pub use sg::SgTransport;
#[cfg(target_os = "linux")]
pub use transport::{LinuxScsiAbi, LinuxScsiTransport};

/// Failure before a Linux SCSI command produced a trustworthy completion.
#[derive(Debug)]
pub enum LinuxScsiError {
    /// Opening the device or executing its ioctl failed.
    Io(io::Error),
    /// The caller's buffer length disagrees with the request.
    BufferLength {
        /// Length declared by the request.
        expected: u32,
        /// Actual caller-owned buffer length.
        actual: usize,
    },
    /// The request direction and transfer length are inconsistent.
    InvalidDataPhase {
        /// Requested direction.
        direction: DataDirection,
        /// Requested transfer length.
        transfer_len: u32,
    },
    /// A zero command timeout was supplied.
    InvalidTimeout,
    /// A numeric result from the kernel cannot be represented portably.
    KernelFieldOutOfRange {
        /// UAPI field name.
        field: &'static str,
        /// Value returned by the kernel.
        value: u32,
    },
    /// The kernel returned an invalid residual length.
    InvalidResidual {
        /// Residual returned by the active data direction.
        residual: i32,
        /// Requested transfer length.
        transfer_len: u32,
    },
}

impl fmt::Display for LinuxScsiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "Linux SCSI I/O failed: {error}"),
            Self::BufferLength { expected, actual } => write!(
                formatter,
                "MMC request declares {expected} bytes but the buffer has {actual}"
            ),
            Self::InvalidDataPhase {
                direction,
                transfer_len,
            } => write!(
                formatter,
                "invalid MMC data phase {direction:?} with {transfer_len} bytes"
            ),
            Self::InvalidTimeout => formatter.write_str("MMC timeout must be nonzero"),
            Self::KernelFieldOutOfRange { field, value } => {
                write!(formatter, "kernel {field} value {value} is out of range")
            }
            Self::InvalidResidual {
                residual,
                transfer_len,
            } => write!(
                formatter,
                "kernel residual {residual} is invalid for {transfer_len} requested bytes"
            ),
        }
    }
}

impl std::error::Error for LinuxScsiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for LinuxScsiError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg(any(target_os = "linux", test))]
struct RawCompletion<'a> {
    device_status: u32,
    transport_status: u32,
    driver_status: u32,
    duration_ms: u32,
    response: &'a [u8],
    residual: i32,
}

#[cfg(any(target_os = "linux", test))]
fn validate_request(request: MmcRequest, data_len: usize) -> Result<(), LinuxScsiError> {
    if usize::try_from(request.transfer_len).ok() != Some(data_len) {
        return Err(LinuxScsiError::BufferLength {
            expected: request.transfer_len,
            actual: data_len,
        });
    }
    let valid_data_phase = match request.direction {
        DataDirection::None => request.transfer_len == 0,
        DataDirection::FromDrive | DataDirection::ToDrive => request.transfer_len != 0,
    };
    if !valid_data_phase {
        return Err(LinuxScsiError::InvalidDataPhase {
            direction: request.direction,
            transfer_len: request.transfer_len,
        });
    }
    if request.timeout_ms == 0 {
        return Err(LinuxScsiError::InvalidTimeout);
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn portable_completion(
    request: MmcRequest,
    raw: RawCompletion<'_>,
) -> Result<MmcCompletion, LinuxScsiError> {
    let scsi_status =
        u8::try_from(raw.device_status).map_err(|_| LinuxScsiError::KernelFieldOutOfRange {
            field: "device_status",
            value: raw.device_status,
        })?;
    let host_status =
        u16::try_from(raw.transport_status).map_err(|_| LinuxScsiError::KernelFieldOutOfRange {
            field: "transport_status",
            value: raw.transport_status,
        })?;
    let driver_status =
        u16::try_from(raw.driver_status).map_err(|_| LinuxScsiError::KernelFieldOutOfRange {
            field: "driver_status",
            value: raw.driver_status,
        })?;
    let residual = u32::try_from(raw.residual).map_err(|_| LinuxScsiError::InvalidResidual {
        residual: raw.residual,
        transfer_len: request.transfer_len,
    })?;
    if residual > request.transfer_len {
        return Err(LinuxScsiError::InvalidResidual {
            residual: raw.residual,
            transfer_len: request.transfer_len,
        });
    }
    let sense =
        SenseData::new(raw.response).map_err(|length| LinuxScsiError::KernelFieldOutOfRange {
            field: "response_len",
            value: u32::try_from(length).unwrap_or(u32::MAX),
        })?;

    Ok(MmcCompletion {
        scsi_status,
        host_status,
        driver_status,
        residual,
        duration_ms: raw.duration_ms,
        sense,
    })
}

#[cfg(test)]
mod tests {
    use super::{LinuxScsiError, RawCompletion, portable_completion, validate_request};
    use dvd_p4_mmc::{DataDirection, MmcRequest, commands};

    fn inquiry() -> MmcRequest {
        MmcRequest::new(commands::inquiry(), DataDirection::FromDrive, 36, 10_000)
    }

    #[test]
    fn request_requires_exact_buffer_and_consistent_data_phase() {
        assert!(validate_request(inquiry(), 36).is_ok());
        assert!(matches!(
            validate_request(inquiry(), 35),
            Err(LinuxScsiError::BufferLength { .. })
        ));
        assert!(matches!(
            validate_request(
                MmcRequest::new(commands::inquiry(), DataDirection::None, 36, 10_000),
                36
            ),
            Err(LinuxScsiError::InvalidDataPhase { .. })
        ));
        assert!(matches!(
            validate_request(
                MmcRequest::new(commands::inquiry(), DataDirection::FromDrive, 36, 0),
                36
            ),
            Err(LinuxScsiError::InvalidTimeout)
        ));
    }

    #[test]
    fn completion_preserves_status_sense_and_residual() {
        let completion = portable_completion(
            inquiry(),
            RawCompletion {
                device_status: 2,
                transport_status: 3,
                driver_status: 4,
                duration_ms: 25,
                response: &[0x70, 0, 6, 0, 0],
                residual: 7,
            },
        )
        .unwrap();
        assert_eq!(completion.scsi_status, 2);
        assert_eq!(completion.host_status, 3);
        assert_eq!(completion.driver_status, 4);
        assert_eq!(completion.duration_ms, 25);
        assert_eq!(completion.residual, 7);
        assert_eq!(completion.sense.as_bytes(), &[0x70, 0, 6, 0, 0]);
    }

    #[test]
    fn completion_rejects_invalid_kernel_values() {
        let raw = RawCompletion {
            device_status: 0,
            transport_status: 0,
            driver_status: 0,
            duration_ms: 0,
            response: &[],
            residual: -1,
        };
        assert!(matches!(
            portable_completion(inquiry(), raw),
            Err(LinuxScsiError::InvalidResidual { residual: -1, .. })
        ));

        assert!(matches!(
            portable_completion(
                inquiry(),
                RawCompletion {
                    residual: 37,
                    ..raw
                }
            ),
            Err(LinuxScsiError::InvalidResidual { residual: 37, .. })
        ));

        assert!(matches!(
            portable_completion(
                inquiry(),
                RawCompletion {
                    device_status: 256,
                    residual: 0,
                    ..raw
                }
            ),
            Err(LinuxScsiError::KernelFieldOutOfRange {
                field: "device_status",
                ..
            })
        ));
    }
}
