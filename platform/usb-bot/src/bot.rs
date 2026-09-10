//! Bulk-Only Transport state machine over abstract pipes.
//!
//! Clause references are to USB Mass Storage Class Bulk-Only Transport,
//! revision 1.0 (September 1999): 5.1 CBW, 5.2 CSW, 5.3 command, data, and
//! status transports, 5.3.4 reset recovery, 6.6 host requirements, 6.7 host
//! error handling. The pipes are abstract so the machine is unit-tested with a
//! scripted device.

use core::fmt;
use std::time::{Duration, Instant};

use dvd_p4_mmc::{DataDirection, MAX_CDB_LEN, MmcCompletion, MmcRequest, SenseData, commands};

/// Command Block Wrapper length (clause 5.1).
pub const CBW_LEN: usize = 31;
/// Command Status Wrapper length (clause 5.2).
pub const CSW_LEN: usize = 13;
/// `dCBWSignature`, "USBC" little-endian (clause 5.1).
const CBW_SIGNATURE: u32 = 0x4342_5355;
/// `dCSWSignature`, "USBS" little-endian (clause 5.2).
const CSW_SIGNATURE: u32 = 0x5342_5355;
/// `bmCBWFlags` bit 7: the data transfer is device to host (clause 5.1).
const CBW_FLAG_DATA_IN: u8 = 0x80;

/// Linux `host_byte` value for a command that completed on the bus.
pub const HOST_STATUS_OK: u16 = 0;
/// Linux `host_byte` `DID_TIME_OUT`: a phase exceeded the request timeout.
pub const HOST_STATUS_TIMEOUT: u16 = 0x03;
/// Linux `host_byte` `DID_ERROR`: the transport failed and was reset.
pub const HOST_STATUS_ERROR: u16 = 0x07;
/// SCSI `CHECK CONDITION` status carried when the device reports failure.
const SCSI_STATUS_CHECK_CONDITION: u8 = 0x02;
/// Sense bytes requested after a failed CSW; matches the kernel's auto-sense.
const AUTO_SENSE_LEN: u8 = 18;
/// Bound on the class-specific reset request during recovery.
const RESET_TIMEOUT: Duration = Duration::from_secs(5);

/// `bCSWStatus` values (clause 5.2, table 5.3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CswStatus {
    /// Command passed.
    Passed = 0,
    /// Command failed; the host must fetch sense data.
    Failed = 1,
    /// Phase error; the host must perform reset recovery.
    PhaseError = 2,
}

/// Decoded Command Status Wrapper.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Csw {
    /// `dCSWTag`, echoed from the CBW.
    pub tag: u32,
    /// `dCSWDataResidue`: requested bytes the device did not process.
    pub data_residue: u32,
    /// `bCSWStatus`.
    pub status: CswStatus,
}

/// A CSW the host must not trust (clause 6.3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CswError {
    /// The status transport returned other than 13 bytes.
    Length(usize),
    /// `dCSWSignature` is not "USBS".
    Signature(u32),
    /// `dCSWTag` does not echo the CBW tag.
    Tag {
        /// Tag sent in the CBW.
        expected: u32,
        /// Tag returned in the CSW.
        actual: u32,
    },
    /// `dCSWDataResidue` exceeds the requested transfer.
    Residue {
        /// Residue returned in the CSW.
        residue: u32,
        /// `dCBWDataTransferLength` of the command.
        transfer_len: u32,
    },
    /// `bCSWStatus` is reserved.
    Status(u8),
}

impl fmt::Display for CswError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(length) => write!(formatter, "CSW is {length} bytes, not {CSW_LEN}"),
            Self::Signature(signature) => {
                write!(formatter, "CSW signature {signature:#010x} is not USBS")
            }
            Self::Tag { expected, actual } => {
                write!(
                    formatter,
                    "CSW tag {actual:#x} does not echo CBW tag {expected:#x}"
                )
            }
            Self::Residue {
                residue,
                transfer_len,
            } => write!(
                formatter,
                "CSW residue {residue} exceeds the {transfer_len}-byte transfer"
            ),
            Self::Status(status) => write!(formatter, "CSW status {status:#04x} is reserved"),
        }
    }
}

/// Encodes a Command Block Wrapper (clause 5.1).
///
/// `bmCBWFlags` carries the direction only when a data phase exists; the
/// device ignores the bit for a zero-length transfer.
#[must_use]
pub fn encode_cbw(tag: u32, lun: u8, request: &MmcRequest) -> [u8; CBW_LEN] {
    let mut bytes = [0; CBW_LEN];
    bytes[..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
    bytes[4..8].copy_from_slice(&tag.to_le_bytes());
    bytes[8..12].copy_from_slice(&request.transfer_len.to_le_bytes());
    bytes[12] = match request.direction {
        DataDirection::FromDrive => CBW_FLAG_DATA_IN,
        DataDirection::None | DataDirection::ToDrive => 0,
    };
    bytes[13] = lun & 0x0f;
    bytes[14] = request.cdb.len();
    let cdb = request.cdb.as_bytes();
    bytes[15..15 + cdb.len()].copy_from_slice(cdb);
    debug_assert!(cdb.len() <= MAX_CDB_LEN);
    bytes
}

/// Decodes and validates a Command Status Wrapper (clauses 5.2 and 6.3).
///
/// # Errors
///
/// Returns the first check the CSW fails; the caller must then perform reset
/// recovery because the transport state is unknown.
pub fn decode_csw(bytes: &[u8], expected_tag: u32, transfer_len: u32) -> Result<Csw, CswError> {
    let bytes: &[u8; CSW_LEN] = bytes
        .try_into()
        .map_err(|_| CswError::Length(bytes.len()))?;
    let signature = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if signature != CSW_SIGNATURE {
        return Err(CswError::Signature(signature));
    }
    let tag = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if tag != expected_tag {
        return Err(CswError::Tag {
            expected: expected_tag,
            actual: tag,
        });
    }
    let data_residue = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if data_residue > transfer_len {
        return Err(CswError::Residue {
            residue: data_residue,
            transfer_len,
        });
    }
    let status = match bytes[12] {
        0 => CswStatus::Passed,
        1 => CswStatus::Failed,
        2 => CswStatus::PhaseError,
        other => return Err(CswError::Status(other)),
    };
    Ok(Csw {
        tag,
        data_residue,
        status,
    })
}

/// Failure of one pipe operation, as seen by the state machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PipeError {
    /// The endpoint returned STALL.
    Stall,
    /// The operation did not complete within its timeout.
    Timeout,
    /// The device left the bus.
    Disconnected,
    /// Any other host-controller or protocol failure.
    Fault(String),
}

impl fmt::Display for PipeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stall => formatter.write_str("endpoint stalled"),
            Self::Timeout => formatter.write_str("transfer timed out"),
            Self::Disconnected => formatter.write_str("device disconnected"),
            Self::Fault(reason) => formatter.write_str(reason),
        }
    }
}

/// The two bulk pipes and the class-specific requests of one BOT interface.
pub trait BotPipes {
    /// Sends every byte on the bulk OUT pipe.
    ///
    /// # Errors
    ///
    /// Returns the pipe failure; a partial transfer is a failure.
    fn send(&mut self, bytes: &[u8], timeout: Duration) -> Result<(), PipeError>;

    /// Receives up to `destination.len()` bytes on the bulk IN pipe and
    /// returns the count. The transfer ends at a short packet.
    ///
    /// # Errors
    ///
    /// Returns the pipe failure, including a device that sends more than
    /// `destination.len()` bytes.
    fn receive(&mut self, destination: &mut [u8], timeout: Duration) -> Result<usize, PipeError>;

    /// Clears the bulk IN halt (clause 5.3.4 step 2).
    ///
    /// # Errors
    ///
    /// Returns the control-request failure.
    fn clear_in_halt(&mut self) -> Result<(), PipeError>;

    /// Clears the bulk OUT halt (clause 5.3.4 step 3).
    ///
    /// # Errors
    ///
    /// Returns the control-request failure.
    fn clear_out_halt(&mut self) -> Result<(), PipeError>;

    /// Sends Bulk-Only Mass Storage Reset (clause 3.1).
    ///
    /// # Errors
    ///
    /// Returns the control-request failure.
    fn mass_storage_reset(&mut self, timeout: Duration) -> Result<(), PipeError>;
}

/// Transport phase in which a failure occurred.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BotPhase {
    /// CBW transfer (clause 5.3.1).
    Command,
    /// Device-to-host data transfer (clause 5.3.2).
    DataIn,
    /// Host-to-device data transfer (clause 5.3.2).
    DataOut,
    /// CSW transfer (clause 5.3.3).
    Status,
    /// Reset recovery (clause 5.3.4).
    Recovery,
}

impl fmt::Display for BotPhase {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Command => "command",
            Self::DataIn => "data-in",
            Self::DataOut => "data-out",
            Self::Status => "status",
            Self::Recovery => "recovery",
        })
    }
}

/// A transport failure that reset recovery repaired. The command completes
/// with a nonzero host status so the caller keeps the drive session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportFault {
    /// The device rejected the CBW with STALL (clause 6.6.1).
    CbwStalled,
    /// A phase exceeded the request deadline.
    Timeout(BotPhase),
    /// The CSW read stalled twice (clause 6.7).
    CswStalled,
    /// The CSW failed validation (clause 6.3).
    InvalidCsw(CswError),
    /// The device reported `bCSWStatus` phase error.
    PhaseError,
}

impl fmt::Display for TransportFault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CbwStalled => formatter.write_str("device stalled the CBW"),
            Self::Timeout(phase) => write!(formatter, "{phase} phase timed out"),
            Self::CswStalled => formatter.write_str("CSW read stalled twice"),
            Self::InvalidCsw(error) => write!(formatter, "invalid CSW: {error}"),
            Self::PhaseError => formatter.write_str("device reported a phase error"),
        }
    }
}

/// Failure before a command produced a trustworthy completion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UsbBotError {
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
    /// A pipe failed in a way reset recovery cannot repair.
    Pipe {
        /// Phase that failed.
        phase: BotPhase,
        /// Pipe failure.
        error: PipeError,
    },
    /// Reset recovery itself failed; the interface must be reopened.
    Recovery(PipeError),
}

impl fmt::Display for UsbBotError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
            Self::Pipe { phase, error } => {
                write!(formatter, "USB BOT {phase} phase failed: {error}")
            }
            Self::Recovery(error) => {
                write!(formatter, "USB BOT reset recovery failed: {error}")
            }
        }
    }
}

impl std::error::Error for UsbBotError {}

enum CommandOutcome {
    Passed { residual: u32 },
    Failed { residual: u32 },
    Transport { host_status: u16 },
}

enum StatusRead {
    Received(usize),
    Stalled,
    TimedOut,
}

/// Runs MMC requests through the BOT state machine on any [`BotPipes`].
#[derive(Debug)]
pub struct BotExecutor<P> {
    pipes: P,
    lun: u8,
    next_tag: u32,
    last_fault: Option<TransportFault>,
}

impl<P: BotPipes> BotExecutor<P> {
    /// Wraps the pipes of one interface, addressing logical unit `lun`.
    pub const fn new(pipes: P, lun: u8) -> Self {
        Self {
            pipes,
            lun,
            next_tag: 1,
            last_fault: None,
        }
    }

    /// Returns the fault behind the most recent completion whose host status
    /// is nonzero, if any.
    #[must_use]
    pub const fn last_fault(&self) -> Option<TransportFault> {
        self.last_fault
    }

    /// Borrows the underlying pipes mutably, for requests outside a command.
    pub const fn pipes_mut(&mut self) -> &mut P {
        &mut self.pipes
    }

    /// Executes one request and its optional data phase.
    ///
    /// A device-reported failure is followed by REQUEST SENSE, and the
    /// completion carries `CHECK CONDITION` with the raw sense bytes. A
    /// transport failure that reset recovery repairs completes with a Linux
    /// `host_byte` value in `host_status` ([`HOST_STATUS_ERROR`] or
    /// [`HOST_STATUS_TIMEOUT`]) and the fault is kept for [`Self::last_fault`].
    ///
    /// # Errors
    ///
    /// Returns a request validation failure, a disconnect, an unrecoverable
    /// pipe fault, or a failed reset recovery.
    pub fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, UsbBotError> {
        validate_request(request, data.len())?;
        let started = Instant::now();
        let timeout = Duration::from_millis(u64::from(request.timeout_ms));
        let outcome = self.run_command(request, data, started + timeout)?;
        let mut completion = MmcCompletion {
            scsi_status: 0,
            host_status: HOST_STATUS_OK,
            driver_status: 0,
            residual: request.transfer_len,
            duration_ms: 0,
            sense: SenseData::EMPTY,
        };
        match outcome {
            CommandOutcome::Passed { residual } => completion.residual = residual,
            CommandOutcome::Failed { residual } => {
                completion.residual = residual;
                completion.scsi_status = SCSI_STATUS_CHECK_CONDITION;
                match self.request_sense(Instant::now() + timeout)? {
                    Some(sense) => completion.sense = sense,
                    None => completion.host_status = HOST_STATUS_ERROR,
                }
            }
            CommandOutcome::Transport { host_status } => completion.host_status = host_status,
        }
        completion.duration_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        Ok(completion)
    }

    fn run_command(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
        deadline: Instant,
    ) -> Result<CommandOutcome, UsbBotError> {
        let tag = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1);
        let cbw = encode_cbw(tag, self.lun, &request);
        match self.pipes.send(&cbw, remaining(deadline)) {
            Ok(()) => {}
            Err(PipeError::Stall) => {
                return self.recover(TransportFault::CbwStalled, HOST_STATUS_ERROR);
            }
            Err(PipeError::Timeout) => {
                return self.recover(
                    TransportFault::Timeout(BotPhase::Command),
                    HOST_STATUS_TIMEOUT,
                );
            }
            Err(error) => {
                return Err(UsbBotError::Pipe {
                    phase: BotPhase::Command,
                    error,
                });
            }
        }

        let mut processed = 0;
        match request.direction {
            DataDirection::None => {}
            DataDirection::FromDrive => match self.pipes.receive(data, remaining(deadline)) {
                Ok(count) => processed = count,
                // Clause 6.7.2 case 5: the device may stall a shorter-than-
                // expected data-in; the host clears the halt and reads the CSW.
                Err(PipeError::Stall) => self.clear_halt(BotPhase::DataIn)?,
                Err(PipeError::Timeout) => {
                    return self.recover(
                        TransportFault::Timeout(BotPhase::DataIn),
                        HOST_STATUS_TIMEOUT,
                    );
                }
                Err(error) => {
                    return Err(UsbBotError::Pipe {
                        phase: BotPhase::DataIn,
                        error,
                    });
                }
            },
            DataDirection::ToDrive => match self.pipes.send(data, remaining(deadline)) {
                Ok(()) => processed = data.len(),
                // Clause 6.7.3 case 11: the device may stall a shorter-than-
                // expected data-out; the host clears the halt and reads the CSW.
                Err(PipeError::Stall) => self.clear_halt(BotPhase::DataOut)?,
                Err(PipeError::Timeout) => {
                    return self.recover(
                        TransportFault::Timeout(BotPhase::DataOut),
                        HOST_STATUS_TIMEOUT,
                    );
                }
                Err(error) => {
                    return Err(UsbBotError::Pipe {
                        phase: BotPhase::DataOut,
                        error,
                    });
                }
            },
        }

        let mut csw_bytes = [0; CSW_LEN];
        let count = match self.read_status(&mut csw_bytes, deadline)? {
            StatusRead::Received(count) => count,
            StatusRead::Stalled => {
                return self.recover(TransportFault::CswStalled, HOST_STATUS_ERROR);
            }
            StatusRead::TimedOut => {
                return self.recover(
                    TransportFault::Timeout(BotPhase::Status),
                    HOST_STATUS_TIMEOUT,
                );
            }
        };
        let csw = match decode_csw(&csw_bytes[..count], tag, request.transfer_len) {
            Ok(csw) => csw,
            Err(error) => {
                return self.recover(TransportFault::InvalidCsw(error), HOST_STATUS_ERROR);
            }
        };
        let processed = u32::try_from(processed).unwrap_or(u32::MAX);
        let residual = csw
            .data_residue
            .max(request.transfer_len.saturating_sub(processed));
        match csw.status {
            CswStatus::Passed => Ok(CommandOutcome::Passed { residual }),
            CswStatus::Failed => Ok(CommandOutcome::Failed { residual }),
            CswStatus::PhaseError => self.recover(TransportFault::PhaseError, HOST_STATUS_ERROR),
        }
    }

    /// Reads the CSW, clearing one bulk IN stall and retrying once (clause
    /// 5.3.3 and figure 2).
    fn read_status(
        &mut self,
        csw: &mut [u8; CSW_LEN],
        deadline: Instant,
    ) -> Result<StatusRead, UsbBotError> {
        for attempt in 0..2 {
            match self.pipes.receive(csw, remaining(deadline)) {
                Ok(count) => return Ok(StatusRead::Received(count)),
                Err(PipeError::Stall) if attempt == 0 => self.clear_halt(BotPhase::Status)?,
                Err(PipeError::Stall) => return Ok(StatusRead::Stalled),
                Err(PipeError::Timeout) => return Ok(StatusRead::TimedOut),
                Err(error) => {
                    return Err(UsbBotError::Pipe {
                        phase: BotPhase::Status,
                        error,
                    });
                }
            }
        }
        Ok(StatusRead::Stalled)
    }

    fn clear_halt(&mut self, phase: BotPhase) -> Result<(), UsbBotError> {
        let result = match phase {
            BotPhase::DataOut => self.pipes.clear_out_halt(),
            _ => self.pipes.clear_in_halt(),
        };
        result.map_err(|error| UsbBotError::Pipe { phase, error })
    }

    /// Reset recovery (clause 5.3.4): Bulk-Only Mass Storage Reset, then clear
    /// both bulk halts. The command completes with `host_status`.
    fn recover(
        &mut self,
        fault: TransportFault,
        host_status: u16,
    ) -> Result<CommandOutcome, UsbBotError> {
        self.pipes
            .mass_storage_reset(RESET_TIMEOUT)
            .and_then(|()| self.pipes.clear_in_halt())
            .and_then(|()| self.pipes.clear_out_halt())
            .map_err(UsbBotError::Recovery)?;
        self.last_fault = Some(fault);
        Ok(CommandOutcome::Transport { host_status })
    }

    /// Fetches fixed-format sense after a failed CSW. Returns `None` when the
    /// device cannot report sense, which the caller maps to a host error.
    fn request_sense(&mut self, deadline: Instant) -> Result<Option<SenseData>, UsbBotError> {
        let mut sense = [0; AUTO_SENSE_LEN as usize];
        let request = MmcRequest::new(
            commands::request_sense(AUTO_SENSE_LEN),
            DataDirection::FromDrive,
            u32::from(AUTO_SENSE_LEN),
            1,
        );
        match self.run_command(request, &mut sense, deadline)? {
            CommandOutcome::Passed { residual } => {
                let valid = usize::from(AUTO_SENSE_LEN).saturating_sub(
                    usize::try_from(residual).unwrap_or(usize::from(AUTO_SENSE_LEN)),
                );
                Ok(SenseData::new(&sense[..valid]).ok())
            }
            CommandOutcome::Failed { .. } | CommandOutcome::Transport { .. } => Ok(None),
        }
    }
}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn validate_request(request: MmcRequest, data_len: usize) -> Result<(), UsbBotError> {
    if usize::try_from(request.transfer_len).ok() != Some(data_len) {
        return Err(UsbBotError::BufferLength {
            expected: request.transfer_len,
            actual: data_len,
        });
    }
    let valid_data_phase = match request.direction {
        DataDirection::None => request.transfer_len == 0,
        DataDirection::FromDrive | DataDirection::ToDrive => request.transfer_len != 0,
    };
    if !valid_data_phase {
        return Err(UsbBotError::InvalidDataPhase {
            direction: request.direction,
            transfer_len: request.transfer_len,
        });
    }
    if request.timeout_ms == 0 {
        return Err(UsbBotError::InvalidTimeout);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::{
        BotExecutor, BotPhase, BotPipes, CBW_LEN, CSW_LEN, CswError, CswStatus, Duration,
        HOST_STATUS_ERROR, HOST_STATUS_TIMEOUT, PipeError, TransportFault, UsbBotError, decode_csw,
        encode_cbw,
    };
    use dvd_p4_mmc::{Cdb, DataDirection, MmcRequest, commands};

    #[derive(Debug)]
    enum Step {
        Send(Vec<u8>, Result<(), PipeError>),
        Receive(Vec<u8>, Result<(), PipeError>),
        ClearIn,
        ClearOut,
        Reset,
    }

    struct Scripted {
        steps: VecDeque<Step>,
    }

    impl Scripted {
        fn new(steps: Vec<Step>) -> Self {
            Self {
                steps: steps.into(),
            }
        }

        fn next(&mut self, doing: &str) -> Step {
            self.steps
                .pop_front()
                .unwrap_or_else(|| panic!("unexpected {doing} after the script ended"))
        }
    }

    impl Drop for Scripted {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                assert!(self.steps.is_empty(), "unused steps: {:?}", self.steps);
            }
        }
    }

    impl BotPipes for Scripted {
        fn send(&mut self, bytes: &[u8], _timeout: Duration) -> Result<(), PipeError> {
            match self.next("send") {
                Step::Send(expected, result) => {
                    assert_eq!(bytes, expected.as_slice());
                    result
                }
                other => panic!("expected {other:?}, got send"),
            }
        }

        fn receive(
            &mut self,
            destination: &mut [u8],
            _timeout: Duration,
        ) -> Result<usize, PipeError> {
            match self.next("receive") {
                Step::Receive(data, result) => {
                    result?;
                    assert!(data.len() <= destination.len());
                    destination[..data.len()].copy_from_slice(&data);
                    Ok(data.len())
                }
                other => panic!("expected {other:?}, got receive"),
            }
        }

        fn clear_in_halt(&mut self) -> Result<(), PipeError> {
            match self.next("clear_in_halt") {
                Step::ClearIn => Ok(()),
                other => panic!("expected {other:?}, got clear_in_halt"),
            }
        }

        fn clear_out_halt(&mut self) -> Result<(), PipeError> {
            match self.next("clear_out_halt") {
                Step::ClearOut => Ok(()),
                other => panic!("expected {other:?}, got clear_out_halt"),
            }
        }

        fn mass_storage_reset(&mut self, _timeout: Duration) -> Result<(), PipeError> {
            match self.next("mass_storage_reset") {
                Step::Reset => Ok(()),
                other => panic!("expected {other:?}, got mass_storage_reset"),
            }
        }
    }

    struct ResetFails;
    impl BotPipes for ResetFails {
        fn send(&mut self, _: &[u8], _: Duration) -> Result<(), PipeError> {
            Err(PipeError::Stall)
        }
        fn receive(&mut self, _: &mut [u8], _: Duration) -> Result<usize, PipeError> {
            unreachable!()
        }
        fn clear_in_halt(&mut self) -> Result<(), PipeError> {
            unreachable!()
        }
        fn clear_out_halt(&mut self) -> Result<(), PipeError> {
            unreachable!()
        }
        fn mass_storage_reset(&mut self, _: Duration) -> Result<(), PipeError> {
            Err(PipeError::Disconnected)
        }
    }

    fn inquiry() -> MmcRequest {
        MmcRequest::new(commands::inquiry(), DataDirection::FromDrive, 36, 10_000)
    }

    fn csw(tag: u32, residue: u32, status: u8) -> Vec<u8> {
        let mut bytes = b"USBS".to_vec();
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&residue.to_le_bytes());
        bytes.push(status);
        bytes
    }

    fn recovery() -> [Step; 3] {
        [Step::Reset, Step::ClearIn, Step::ClearOut]
    }

    fn sense_cbw(tag: u32) -> Vec<u8> {
        encode_cbw(
            tag,
            0,
            &MmcRequest::new(commands::request_sense(18), DataDirection::FromDrive, 18, 1),
        )
        .to_vec()
    }

    #[test]
    fn cbw_layout_is_byte_exact() {
        let cbw = encode_cbw(0x0403_0201, 3, &inquiry());
        let mut expected = [0_u8; CBW_LEN];
        expected[..4].copy_from_slice(b"USBC");
        expected[4..8].copy_from_slice(&[1, 2, 3, 4]);
        expected[8..12].copy_from_slice(&[36, 0, 0, 0]);
        expected[12] = 0x80;
        expected[13] = 3;
        expected[14] = 6;
        expected[15..21].copy_from_slice(&[0x12, 0, 0, 0, 36, 0]);
        assert_eq!(cbw, expected);

        let write = MmcRequest::new(
            Cdb::new(&[0x2a, 0, 0, 0, 0, 0, 0, 0, 1, 0]).unwrap(),
            DataDirection::ToDrive,
            2_048,
            1_000,
        );
        let cbw = encode_cbw(1, 0, &write);
        assert_eq!(cbw[12], 0);
        assert_eq!(cbw[14], 10);
        assert_eq!(&cbw[15..25], write.cdb.as_bytes());
        assert!(cbw[25..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn csw_decoding_checks_every_field() {
        assert_eq!(
            decode_csw(&csw(7, 4, 0), 7, 36),
            Ok(super::Csw {
                tag: 7,
                data_residue: 4,
                status: CswStatus::Passed
            })
        );
        assert_eq!(
            decode_csw(&csw(7, 0, 0)[..12], 7, 36),
            Err(CswError::Length(12))
        );
        let mut bad = csw(7, 0, 0);
        bad[0] = b'X';
        assert!(matches!(
            decode_csw(&bad, 7, 36),
            Err(CswError::Signature(_))
        ));
        assert_eq!(
            decode_csw(&csw(8, 0, 0), 7, 36),
            Err(CswError::Tag {
                expected: 7,
                actual: 8
            })
        );
        assert_eq!(
            decode_csw(&csw(7, 37, 0), 7, 36),
            Err(CswError::Residue {
                residue: 37,
                transfer_len: 36
            })
        );
        assert_eq!(decode_csw(&csw(7, 0, 3), 7, 36), Err(CswError::Status(3)));
        assert_eq!(
            decode_csw(&csw(7, 0, 2), 7, 36).unwrap().status,
            CswStatus::PhaseError
        );
    }

    #[test]
    fn data_in_command_round_trips_and_tags_increment() {
        let identity: Vec<u8> = (0..36).collect();
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(identity.clone(), Ok(())),
            Step::Receive(csw(1, 0, 0), Ok(())),
            Step::Send(encode_cbw(2, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(identity[..20].to_vec(), Ok(())),
            Step::Receive(csw(2, 16, 0), Ok(())),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        let mut data = [0_u8; 36];
        let completion = executor.execute(inquiry(), &mut data).unwrap();
        assert!(completion.is_good());
        assert_eq!(completion.residual, 0);
        assert_eq!(data.as_slice(), identity.as_slice());
        assert!(completion.sense.is_empty());

        let completion = executor.execute(inquiry(), &mut data).unwrap();
        assert!(completion.is_good());
        assert_eq!(completion.residual, 16);
        assert_eq!(executor.last_fault(), None);
    }

    #[test]
    fn data_out_command_sends_payload_then_reads_status() {
        let write = MmcRequest::new(
            Cdb::new(&[0x2a, 0, 0, 0, 0, 0, 0, 0, 1, 0]).unwrap(),
            DataDirection::ToDrive,
            4,
            1_000,
        );
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &write).to_vec(), Ok(())),
            Step::Send(vec![9, 8, 7, 6], Ok(())),
            Step::Receive(csw(1, 0, 0), Ok(())),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        let mut data = [9, 8, 7, 6];
        let completion = executor.execute(write, &mut data).unwrap();
        assert!(completion.is_good());
        assert_eq!(completion.residual, 0);
    }

    #[test]
    fn no_data_command_skips_the_data_phase() {
        let request = MmcRequest::new(commands::test_unit_ready(), DataDirection::None, 0, 1_000);
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &request).to_vec(), Ok(())),
            Step::Receive(csw(1, 0, 0), Ok(())),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        assert!(executor.execute(request, &mut []).unwrap().is_good());
    }

    #[test]
    fn short_residual_uses_the_larger_of_csw_and_observed() {
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(vec![1; 10], Ok(())),
            Step::Receive(csw(1, 0, 0), Ok(())),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        let mut data = [0_u8; 36];
        let completion = executor.execute(inquiry(), &mut data).unwrap();
        assert_eq!(completion.residual, 26);
    }

    #[test]
    fn data_in_stall_is_cleared_before_the_status_read() {
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(Vec::new(), Err(PipeError::Stall)),
            Step::ClearIn,
            Step::Receive(csw(1, 36, 1), Ok(())),
            Step::Send(sense_cbw(2), Ok(())),
            Step::Receive(
                vec![0x70, 0, 5, 0, 0, 0, 0, 10, 0, 0, 0, 0, 0x20, 0, 0, 0, 0, 0],
                Ok(()),
            ),
            Step::Receive(csw(2, 0, 0), Ok(())),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        let mut data = [0_u8; 36];
        let completion = executor.execute(inquiry(), &mut data).unwrap();
        assert_eq!(completion.scsi_status, 2);
        assert_eq!(completion.host_status, 0);
        assert_eq!(completion.residual, 36);
        assert_eq!(completion.sense.fixed_sense_key(), Some(5));
        assert_eq!(completion.sense.len(), 18);
    }

    #[test]
    fn data_out_stall_clears_the_out_pipe() {
        let write = MmcRequest::new(
            Cdb::new(&[0x2a, 0, 0, 0, 0, 0, 0, 0, 1, 0]).unwrap(),
            DataDirection::ToDrive,
            4,
            1_000,
        );
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &write).to_vec(), Ok(())),
            Step::Send(vec![1, 2, 3, 4], Err(PipeError::Stall)),
            Step::ClearOut,
            Step::Receive(csw(1, 4, 0), Ok(())),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        let completion = executor.execute(write, &mut [1, 2, 3, 4]).unwrap();
        assert!(completion.is_good());
        assert_eq!(completion.residual, 4);
    }

    #[test]
    fn a_single_status_stall_is_retried() {
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(vec![0; 36], Ok(())),
            Step::Receive(Vec::new(), Err(PipeError::Stall)),
            Step::ClearIn,
            Step::Receive(csw(1, 0, 0), Ok(())),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        let mut data = [0_u8; 36];
        assert!(executor.execute(inquiry(), &mut data).unwrap().is_good());
    }

    #[test]
    fn a_second_status_stall_resets_the_transport() {
        let mut steps = vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(vec![0; 36], Ok(())),
            Step::Receive(Vec::new(), Err(PipeError::Stall)),
            Step::ClearIn,
            Step::Receive(Vec::new(), Err(PipeError::Stall)),
        ];
        steps.extend(recovery());
        let mut executor = BotExecutor::new(Scripted::new(steps), 0);
        let mut data = [0_u8; 36];
        let completion = executor.execute(inquiry(), &mut data).unwrap();
        assert_eq!(completion.host_status, HOST_STATUS_ERROR);
        assert_eq!(completion.residual, 36);
        assert_eq!(executor.last_fault(), Some(TransportFault::CswStalled));
    }

    #[test]
    fn phase_error_and_bad_tag_reset_the_transport() {
        let mut steps = vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(vec![0; 36], Ok(())),
            Step::Receive(csw(1, 0, 2), Ok(())),
        ];
        steps.extend(recovery());
        steps.extend([
            Step::Send(encode_cbw(2, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(vec![0; 36], Ok(())),
            Step::Receive(csw(9, 0, 0), Ok(())),
        ]);
        steps.extend(recovery());
        let mut executor = BotExecutor::new(Scripted::new(steps), 0);
        let mut data = [0_u8; 36];
        let completion = executor.execute(inquiry(), &mut data).unwrap();
        assert_eq!(completion.host_status, HOST_STATUS_ERROR);
        assert_eq!(executor.last_fault(), Some(TransportFault::PhaseError));

        let completion = executor.execute(inquiry(), &mut data).unwrap();
        assert_eq!(completion.host_status, HOST_STATUS_ERROR);
        assert_eq!(
            executor.last_fault(),
            Some(TransportFault::InvalidCsw(CswError::Tag {
                expected: 2,
                actual: 9
            }))
        );
    }

    #[test]
    fn a_stalled_cbw_resets_the_transport() {
        let mut steps = vec![Step::Send(
            encode_cbw(1, 0, &inquiry()).to_vec(),
            Err(PipeError::Stall),
        )];
        steps.extend(recovery());
        let mut executor = BotExecutor::new(Scripted::new(steps), 0);
        let completion = executor.execute(inquiry(), &mut [0; 36]).unwrap();
        assert_eq!(completion.host_status, HOST_STATUS_ERROR);
        assert_eq!(executor.last_fault(), Some(TransportFault::CbwStalled));
    }

    #[test]
    fn a_data_timeout_resets_and_reports_did_time_out() {
        let mut steps = vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(Vec::new(), Err(PipeError::Timeout)),
        ];
        steps.extend(recovery());
        let mut executor = BotExecutor::new(Scripted::new(steps), 0);
        let completion = executor.execute(inquiry(), &mut [0; 36]).unwrap();
        assert_eq!(completion.host_status, HOST_STATUS_TIMEOUT);
        assert_eq!(
            executor.last_fault(),
            Some(TransportFault::Timeout(BotPhase::DataIn))
        );
    }

    #[test]
    fn failed_sense_fetch_reports_a_host_error() {
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(vec![0; 36], Ok(())),
            Step::Receive(csw(1, 0, 1), Ok(())),
            Step::Send(sense_cbw(2), Ok(())),
            Step::Receive(Vec::new(), Ok(())),
            Step::Receive(csw(2, 18, 1), Ok(())),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        let completion = executor.execute(inquiry(), &mut [0; 36]).unwrap();
        assert_eq!(completion.scsi_status, 2);
        assert_eq!(completion.host_status, HOST_STATUS_ERROR);
        assert!(completion.sense.is_empty());
    }

    #[test]
    fn disconnects_and_failed_recovery_are_errors() {
        let pipes = Scripted::new(vec![
            Step::Send(encode_cbw(1, 0, &inquiry()).to_vec(), Ok(())),
            Step::Receive(Vec::new(), Err(PipeError::Disconnected)),
        ]);
        let mut executor = BotExecutor::new(pipes, 0);
        assert_eq!(
            executor.execute(inquiry(), &mut [0; 36]),
            Err(UsbBotError::Pipe {
                phase: BotPhase::DataIn,
                error: PipeError::Disconnected
            })
        );

        let mut executor = BotExecutor::new(ResetFails, 0);
        assert_eq!(
            executor.execute(inquiry(), &mut [0; 36]),
            Err(UsbBotError::Recovery(PipeError::Disconnected))
        );
    }

    #[test]
    fn requests_are_validated_before_any_transfer() {
        let mut executor = BotExecutor::new(Scripted::new(Vec::new()), 0);
        assert!(matches!(
            executor.execute(inquiry(), &mut [0; 35]),
            Err(UsbBotError::BufferLength {
                expected: 36,
                actual: 35
            })
        ));
        assert!(matches!(
            executor.execute(
                MmcRequest::new(commands::inquiry(), DataDirection::None, 36, 10_000),
                &mut [0; 36]
            ),
            Err(UsbBotError::InvalidDataPhase { .. })
        ));
        assert_eq!(
            executor.execute(
                MmcRequest::new(commands::inquiry(), DataDirection::FromDrive, 36, 0),
                &mut [0; 36]
            ),
            Err(UsbBotError::InvalidTimeout)
        );
        assert_eq!(CSW_LEN, 13);
    }
}
