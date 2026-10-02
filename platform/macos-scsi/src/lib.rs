#![doc = "macOS `IOKit` SCSI passthrough for optical drives."]
#![cfg(target_os = "macos")]
#![warn(unsafe_code)]

mod native;

use std::{
    error::Error,
    ffi::CString,
    fmt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use dvd_p4_mmc::{DataDirection, MmcCompletion, MmcRequest, MmcTransport, SenseData};

const TASK_COMPLETE: u32 = 2;
const IO_BUSY: u32 = 0xe000_02d5;
const IO_NOT_FOUND: u32 = 0xe000_02f0;

/// Failure to open an optical drive or execute an MMC request.
#[derive(Debug)]
pub enum MacScsiError {
    /// Path is not a whole macOS disk device.
    InvalidPath,
    /// The request cannot be represented as one Apple SCSI task.
    InvalidRequest(&'static str),
    /// An Apple `IOKit` call failed.
    IoKit {
        /// Call that failed.
        operation: &'static str,
        /// Apple `IOReturn` value.
        code: u32,
    },
    /// The task did not reach a SCSI completion.
    ServiceFailure {
        /// Apple SCSI service response.
        response: u32,
        /// Apple task status.
        status: u32,
    },
    /// Apple returned a completion that exceeds the request or result buffer.
    InvalidCompletion(&'static str),
}

impl fmt::Display for MacScsiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath => {
                formatter.write_str("expected a whole optical drive such as /dev/disk4")
            }
            Self::InvalidRequest(reason) => write!(formatter, "invalid MMC request: {reason}"),
            Self::IoKit { operation, code } => {
                let cause = match *code {
                    IO_BUSY => "drive is busy",
                    IO_NOT_FOUND => "optical drive is not available",
                    _ => "system access failed",
                };
                write!(
                    formatter,
                    "macOS drive {operation} failed (0x{code:08x}): {cause}"
                )
            }
            Self::ServiceFailure { response, status } => write!(
                formatter,
                "macOS SCSI task failed before completion (response={response}, status={status})"
            ),
            Self::InvalidCompletion(reason) => {
                write!(formatter, "invalid macOS SCSI completion: {reason}")
            }
        }
    }
}

impl Error for MacScsiError {}

/// One exclusive `IOKit` SCSI connection to an optical drive.
#[derive(Debug)]
pub struct MacScsiTransport {
    device: native::NativeDevice,
    bsd_name: String,
}

impl MacScsiTransport {
    /// Lists whole optical drive nodes without opening or unmounting them.
    ///
    /// # Errors
    /// Returns an error if `IOKit` cannot enumerate optical media.
    pub fn optical_drives() -> Result<Vec<PathBuf>, MacScsiError> {
        native::optical_drives()
    }

    /// Opens a whole optical drive path, such as `/dev/disk4`.
    ///
    /// # Errors
    /// Returns an error for invalid paths, non-optical devices, or `IOKit` access
    /// failures. An active burn can deny exclusive access.
    pub fn open(path: &Path) -> Result<Self, MacScsiError> {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return Err(MacScsiError::InvalidPath);
        };
        if path.parent() != Some(Path::new("/dev"))
            || !name.starts_with("disk")
            || name.len() == 4
            || !name[4..].bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(MacScsiError::InvalidPath);
        }
        let c_name = CString::new(name).map_err(|_| MacScsiError::InvalidPath)?;
        for attempt in 0..30 {
            match native::NativeDevice::open(&c_name) {
                Ok(device) => {
                    return Ok(Self {
                        device,
                        bsd_name: name.to_owned(),
                    });
                }
                Err(MacScsiError::IoKit {
                    code: IO_BUSY | IO_NOT_FOUND,
                    ..
                }) if attempt < 29 => {}
                Err(error) => return Err(error),
            }
            // Releasing exclusive access restarts macOS's optical driver. A
            // playback worker can open while its BSD node is being restored.
            thread::sleep(Duration::from_millis(100));
        }
        unreachable!("the final attempt returns")
    }

    /// Returns the drive node used to select this optical device.
    #[must_use]
    pub fn bsd_name(&self) -> &str {
        &self.bsd_name
    }
}

impl MmcTransport for MacScsiTransport {
    type Error = MacScsiError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        if usize::try_from(request.transfer_len).ok() != Some(data.len()) {
            return Err(MacScsiError::InvalidRequest(
                "transfer length does not match buffer",
            ));
        }
        if !matches!(request.cdb.len(), 6 | 10 | 12 | 16) {
            return Err(MacScsiError::InvalidRequest(
                "CDB length must be 6, 10, 12, or 16",
            ));
        }
        if request.timeout_ms == 0 {
            return Err(MacScsiError::InvalidRequest("timeout must be nonzero"));
        }
        let valid_phase = match request.direction {
            DataDirection::None => data.is_empty(),
            DataDirection::FromDrive | DataDirection::ToDrive => !data.is_empty(),
        };
        if !valid_phase {
            return Err(MacScsiError::InvalidRequest(
                "data direction and length disagree",
            ));
        }
        let started = Instant::now();
        let raw = self.device.execute(
            request.cdb.as_bytes(),
            request.direction as u8,
            data,
            request.timeout_ms,
        )?;
        if raw.service_response != TASK_COMPLETE {
            return Err(MacScsiError::ServiceFailure {
                response: raw.service_response,
                status: raw.task_status,
            });
        }
        let scsi_status = u8::try_from(raw.task_status)
            .map_err(|_| MacScsiError::InvalidCompletion("task status exceeds one byte"))?;
        let transferred = u32::try_from(raw.transferred)
            .map_err(|_| MacScsiError::InvalidCompletion("transfer count exceeds u32"))?;
        let residual = request.transfer_len.checked_sub(transferred).ok_or(
            MacScsiError::InvalidCompletion("transfer count exceeds request"),
        )?;
        let sense_bytes = raw
            .sense
            .get(..raw.sense_len)
            .ok_or(MacScsiError::InvalidCompletion(
                "sense length exceeds buffer",
            ))?;
        let sense = SenseData::new(sense_bytes)
            .map_err(|_| MacScsiError::InvalidCompletion("sense length exceeds MMC limit"))?;
        Ok(MmcCompletion {
            scsi_status,
            host_status: 0,
            driver_status: 0,
            residual,
            duration_ms: u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX),
            sense,
        })
    }
}
