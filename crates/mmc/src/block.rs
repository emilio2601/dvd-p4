use dvd_p4_media_io::{BlockDevice, DVD_SECTOR_SIZE};

use crate::{
    DataDirection, InquiryData, MmcCompletion, MmcRequest, MmcTransport, ReadCapacity, commands,
};

const COMMAND_TIMEOUT_MS: u32 = 10_000;
const READ_TIMEOUT_MS: u32 = 30_000;
const INQUIRY_LEN: usize = 36;
const CAPACITY_LEN: usize = 8;
// Linux usb-storage caps one bulk-only transfer at 240 sectors (120 KiB).
const MAX_READ_BLOCKS: usize = 32;
const DVD_SECTOR_BYTES: usize = 2_048;
const UNIT_ATTENTION_KEY: u8 = 0x06;

/// Compact command failure retained by the block-device adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MmcCommandFailure {
    /// Raw SCSI status byte.
    pub scsi_status: u8,
    /// Raw backend transport or host status, or zero.
    pub host_status: u16,
    /// Raw backend driver status, or zero.
    pub driver_status: u16,
    /// Untransferred byte count.
    pub residual: u32,
    /// Total raw sense length returned by the transport.
    pub sense_len: u8,
    /// Fixed-format sense key, when available.
    pub sense_key: Option<u8>,
    /// Additional sense code, when available.
    pub asc: Option<u8>,
    /// Additional sense code qualifier, when available.
    pub ascq: Option<u8>,
}

impl From<MmcCompletion> for MmcCommandFailure {
    fn from(completion: MmcCompletion) -> Self {
        let sense = completion.sense.as_bytes();
        Self {
            scsi_status: completion.scsi_status,
            host_status: completion.host_status,
            driver_status: completion.driver_status,
            residual: completion.residual,
            sense_len: completion.sense.len(),
            sense_key: completion.sense.fixed_sense_key(),
            asc: sense.get(12).copied(),
            ascq: sense.get(13).copied(),
        }
    }
}

/// Failure while probing or reading a DVD-sized MMC device.
#[derive(Debug, Eq, PartialEq)]
pub enum MmcDeviceError<E> {
    /// Backend failed before returning a command completion.
    Transport(E),
    /// A command completed with a non-success status.
    Command(MmcCommandFailure),
    /// A successful command reported untransferred bytes.
    ShortTransfer {
        /// Requested byte count.
        expected: u32,
        /// Untransferred byte count.
        residual: u32,
    },
    /// Standard INQUIRY response was malformed.
    InvalidInquiry,
    /// Device is not an MMC optical drive (peripheral device type 5).
    NotOpticalDrive {
        /// Reported peripheral device type.
        peripheral_device_type: u8,
    },
    /// MMC drive did not identify its media as removable.
    NotRemovable,
    /// READ CAPACITY response was malformed.
    InvalidCapacity,
    /// Drive did not report 2048-byte logical blocks.
    InvalidBlockSize {
        /// Reported logical block size.
        actual: u32,
    },
    /// Destination length is not a whole number of logical blocks.
    UnalignedBuffer {
        /// Destination length in bytes.
        len: usize,
    },
    /// Requested range is outside the probed medium or the 32-bit MMC LBA space.
    OutOfRange,
}

/// A probed optical drive exposed as checked 2048-byte logical blocks.
#[derive(Debug)]
pub struct DvdMmcDevice<T> {
    transport: T,
    block_count: u64,
}

impl<T: MmcTransport> DvdMmcDevice<T> {
    /// Identifies the drive, clears bounded unit-attention reports, and reads
    /// the current medium capacity.
    ///
    /// # Errors
    ///
    /// Returns a typed transport, command, response, or geometry failure.
    pub fn probe(mut transport: T) -> Result<Self, MmcDeviceError<T::Error>> {
        let mut inquiry_bytes = [0; INQUIRY_LEN];
        execute_exact(
            &mut transport,
            MmcRequest::new(
                commands::inquiry(),
                DataDirection::FromDrive,
                36,
                COMMAND_TIMEOUT_MS,
            ),
            &mut inquiry_bytes,
        )?;
        let inquiry =
            InquiryData::parse(&inquiry_bytes).map_err(|_| MmcDeviceError::InvalidInquiry)?;
        if inquiry.peripheral_device_type != 5 {
            return Err(MmcDeviceError::NotOpticalDrive {
                peripheral_device_type: inquiry.peripheral_device_type,
            });
        }
        if !inquiry.removable {
            return Err(MmcDeviceError::NotRemovable);
        }

        clear_unit_attention(&mut transport)?;

        let mut capacity_bytes = [0; CAPACITY_LEN];
        execute_exact(
            &mut transport,
            MmcRequest::new(
                commands::read_capacity(),
                DataDirection::FromDrive,
                8,
                COMMAND_TIMEOUT_MS,
            ),
            &mut capacity_bytes,
        )?;
        let capacity =
            ReadCapacity::parse(&capacity_bytes).map_err(|_| MmcDeviceError::InvalidCapacity)?;
        if capacity.block_size != DVD_SECTOR_SIZE {
            return Err(MmcDeviceError::InvalidBlockSize {
                actual: capacity.block_size,
            });
        }

        Ok(Self {
            transport,
            block_count: capacity.block_count,
        })
    }

    /// Returns the underlying transport.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.transport
    }

    /// Borrows the underlying transport for multiplexed companion operations.
    ///
    /// Media parsers use this to emit independent A/V traffic on the same
    /// session between synchronous block reads without exposing drive geometry
    /// internals.
    #[must_use]
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }
}

impl<T: MmcTransport> BlockDevice for DvdMmcDevice<T> {
    type Error = MmcDeviceError<T::Error>;

    fn block_size(&self) -> u32 {
        DVD_SECTOR_SIZE
    }

    fn block_count(&self) -> Option<u64> {
        Some(self.block_count)
    }

    fn read_exact_blocks(&mut self, first_lba: u64, dst: &mut [u8]) -> Result<(), Self::Error> {
        if !dst.len().is_multiple_of(DVD_SECTOR_BYTES) {
            return Err(MmcDeviceError::UnalignedBuffer { len: dst.len() });
        }
        let total_blocks = dst.len() / DVD_SECTOR_BYTES;
        if total_blocks == 0 {
            return Ok(());
        }
        let end_lba = first_lba
            .checked_add(u64::try_from(total_blocks).map_err(|_| MmcDeviceError::OutOfRange)?)
            .ok_or(MmcDeviceError::OutOfRange)?;
        if first_lba > u64::from(u32::MAX) || end_lba > self.block_count {
            return Err(MmcDeviceError::OutOfRange);
        }

        for (chunk_index, chunk) in dst
            .chunks_mut(MAX_READ_BLOCKS * DVD_SECTOR_BYTES)
            .enumerate()
        {
            let chunk_blocks = chunk.len() / DVD_SECTOR_BYTES;
            let lba = first_lba
                + u64::try_from(chunk_index * MAX_READ_BLOCKS)
                    .map_err(|_| MmcDeviceError::OutOfRange)?;
            let request = MmcRequest::new(
                commands::read_12(
                    u32::try_from(lba).map_err(|_| MmcDeviceError::OutOfRange)?,
                    u32::try_from(chunk_blocks).map_err(|_| MmcDeviceError::OutOfRange)?,
                ),
                DataDirection::FromDrive,
                u32::try_from(chunk.len()).map_err(|_| MmcDeviceError::OutOfRange)?,
                READ_TIMEOUT_MS,
            );
            execute_exact(&mut self.transport, request, chunk)?;
        }
        Ok(())
    }
}

fn clear_unit_attention<T: MmcTransport>(
    transport: &mut T,
) -> Result<(), MmcDeviceError<T::Error>> {
    // One report clears a unit-attention condition. The bound accommodates a
    // small queue of independent media/bus changes without polling forever.
    for _ in 0..4 {
        let completion = transport
            .execute(
                MmcRequest::new(
                    commands::test_unit_ready(),
                    DataDirection::None,
                    0,
                    COMMAND_TIMEOUT_MS,
                ),
                &mut [],
            )
            .map_err(MmcDeviceError::Transport)?;
        if completion.is_good() {
            return Ok(());
        }
        if completion.sense.fixed_sense_key() != Some(UNIT_ATTENTION_KEY) {
            return Err(MmcDeviceError::Command(completion.into()));
        }
    }
    let completion = transport
        .execute(
            MmcRequest::new(
                commands::test_unit_ready(),
                DataDirection::None,
                0,
                COMMAND_TIMEOUT_MS,
            ),
            &mut [],
        )
        .map_err(MmcDeviceError::Transport)?;
    if completion.is_good() {
        Ok(())
    } else {
        Err(MmcDeviceError::Command(completion.into()))
    }
}

fn execute_exact<T: MmcTransport>(
    transport: &mut T,
    request: MmcRequest,
    data: &mut [u8],
) -> Result<(), MmcDeviceError<T::Error>> {
    debug_assert_eq!(usize::try_from(request.transfer_len).ok(), Some(data.len()));
    let completion = transport
        .execute(request, data)
        .map_err(MmcDeviceError::Transport)?;
    if !completion.is_good() {
        return Err(MmcDeviceError::Command(completion.into()));
    }
    if completion.residual != 0 {
        return Err(MmcDeviceError::ShortTransfer {
            expected: request.transfer_len,
            residual: completion.residual,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, vec, vec::Vec};

    use dvd_p4_media_io::BlockDevice;

    use super::{DvdMmcDevice, MmcDeviceError};
    use crate::{MmcCompletion, MmcRequest, MmcTransport, SenseData};

    #[derive(Debug)]
    struct Reply {
        opcode: u8,
        data: Vec<u8>,
        completion: MmcCompletion,
    }

    #[derive(Debug)]
    struct FakeTransport {
        replies: VecDeque<Reply>,
        requests: Vec<MmcRequest>,
    }

    impl MmcTransport for FakeTransport {
        type Error = ();

        fn execute(
            &mut self,
            request: MmcRequest,
            data: &mut [u8],
        ) -> Result<MmcCompletion, Self::Error> {
            let reply = self.replies.pop_front().ok_or(())?;
            assert_eq!(request.cdb.as_bytes()[0], reply.opcode);
            assert_eq!(data.len(), reply.data.len());
            data.copy_from_slice(&reply.data);
            self.requests.push(request);
            Ok(reply.completion)
        }
    }

    fn completion() -> MmcCompletion {
        MmcCompletion {
            scsi_status: 0,
            host_status: 0,
            driver_status: 0,
            residual: 0,
            duration_ms: 1,
            sense: SenseData::EMPTY,
        }
    }

    fn probe_replies(block_count: u32) -> VecDeque<Reply> {
        let mut inquiry = vec![0; 36];
        inquiry[0] = 5;
        inquiry[1] = 0x80;
        VecDeque::from([
            Reply {
                opcode: 0x12,
                data: inquiry,
                completion: completion(),
            },
            Reply {
                opcode: 0,
                data: vec![],
                completion: completion(),
            },
            Reply {
                opcode: 0x25,
                data: [
                    (block_count - 1).to_be_bytes().as_slice(),
                    2_048_u32.to_be_bytes().as_slice(),
                ]
                .concat(),
                completion: completion(),
            },
        ])
    }

    #[test]
    fn probes_and_chunks_reads_at_thirty_two_sectors() {
        let mut replies = probe_replies(1_000);
        replies.extend([
            Reply {
                opcode: 0xa8,
                data: vec![0x5a; 32 * 2_048],
                completion: completion(),
            },
            Reply {
                opcode: 0xa8,
                data: vec![0xa5; 6 * 2_048],
                completion: completion(),
            },
        ]);
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        let mut device = DvdMmcDevice::probe(transport).unwrap();
        assert_eq!(device.block_count(), Some(1_000));

        let mut data = vec![0; 38 * 2_048];
        device.read_exact_blocks(20, &mut data).unwrap();
        assert!(data[..32 * 2_048].iter().all(|&byte| byte == 0x5a));
        assert!(data[32 * 2_048..].iter().all(|&byte| byte == 0xa5));

        let transport = device.into_inner();
        assert_eq!(
            transport.requests[3].cdb.as_bytes()[2..6],
            20_u32.to_be_bytes()
        );
        assert_eq!(
            transport.requests[4].cdb.as_bytes()[2..6],
            52_u32.to_be_bytes()
        );
    }

    #[test]
    fn clears_unit_attention_before_capacity() {
        let mut replies = probe_replies(10);
        let capacity = replies.pop_back().unwrap();
        replies.pop_back();
        let unit_attention = MmcCompletion {
            scsi_status: 2,
            sense: SenseData::new(&[0x70, 0, 0x06]).unwrap(),
            ..completion()
        };
        replies.extend([
            Reply {
                opcode: 0,
                data: vec![],
                completion: unit_attention,
            },
            Reply {
                opcode: 0,
                data: vec![],
                completion: completion(),
            },
            capacity,
        ]);
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        assert!(DvdMmcDevice::probe(transport).is_ok());
    }

    #[test]
    fn rejects_non_dvd_geometry_and_bad_ranges() {
        let mut replies = probe_replies(10);
        replies.back_mut().unwrap().data[7] = 1;
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        assert!(matches!(
            DvdMmcDevice::probe(transport),
            Err(MmcDeviceError::InvalidBlockSize { actual: 2_049 })
        ));

        let transport = FakeTransport {
            replies: probe_replies(10),
            requests: vec![],
        };
        let mut device = DvdMmcDevice::probe(transport).unwrap();
        assert_eq!(
            device.read_exact_blocks(9, &mut [0; 2 * 2_048]),
            Err(MmcDeviceError::OutOfRange)
        );
        assert_eq!(
            device.read_exact_blocks(0, &mut [0; 1]),
            Err(MmcDeviceError::UnalignedBuffer { len: 1 })
        );
    }

    #[test]
    fn rejects_non_removable_drive_and_short_read() {
        let mut replies = probe_replies(10);
        replies.front_mut().unwrap().data[1] = 0;
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        assert!(matches!(
            DvdMmcDevice::probe(transport),
            Err(MmcDeviceError::NotRemovable)
        ));

        let mut replies = probe_replies(10);
        replies.push_back(Reply {
            opcode: 0xa8,
            data: vec![0; 2_048],
            completion: MmcCompletion {
                residual: 2_048,
                ..completion()
            },
        });
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        let mut device = DvdMmcDevice::probe(transport).unwrap();
        assert_eq!(
            device.read_exact_blocks(0, &mut [0; 2_048]),
            Err(MmcDeviceError::ShortTransfer {
                expected: 2_048,
                residual: 2_048,
            })
        );
    }
}
