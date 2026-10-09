use crate::{MAX_CDB_LEN, MAX_SENSE_LEN};

/// An owned command descriptor block accepted by the MVP transports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cdb {
    bytes: [u8; MAX_CDB_LEN],
    len: u8,
}

/// Invalid command descriptor block length.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CdbError {
    /// Supplied length.
    pub len: usize,
}

impl Cdb {
    /// Copies a command descriptor block of one through sixteen bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CdbError`] for an empty or overlong command.
    pub fn new(bytes: &[u8]) -> Result<Self, CdbError> {
        if bytes.is_empty() || bytes.len() > MAX_CDB_LEN {
            return Err(CdbError { len: bytes.len() });
        }
        let mut storage = [0; MAX_CDB_LEN];
        storage[..bytes.len()].copy_from_slice(bytes);
        let Ok(len) = u8::try_from(bytes.len()) else {
            return Err(CdbError { len: bytes.len() });
        };
        Ok(Self {
            bytes: storage,
            len,
        })
    }

    /// Returns the significant command bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    /// Returns the command length.
    #[must_use]
    pub const fn len(&self) -> u8 {
        self.len
    }

    /// Returns whether the command is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        false
    }
}

/// Direction of the command's optional data phase, from the initiator's view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum DataDirection {
    /// No data phase.
    None = 0,
    /// Drive to initiator.
    FromDrive = 1,
    /// Initiator to drive.
    ToDrive = 2,
}

impl TryFrom<u8> for DataDirection {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::FromDrive),
            2 => Ok(Self::ToDrive),
            value => Err(value),
        }
    }
}

/// One transport-independent MMC request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MmcRequest {
    /// Command descriptor block.
    pub cdb: Cdb,
    /// Optional data phase direction.
    pub direction: DataDirection,
    /// Expected data phase length in bytes.
    pub transfer_len: u32,
    /// Command deadline in milliseconds.
    pub timeout_ms: u32,
}

impl MmcRequest {
    /// Constructs a request.
    #[must_use]
    pub const fn new(
        cdb: Cdb,
        direction: DataDirection,
        transfer_len: u32,
        timeout_ms: u32,
    ) -> Self {
        Self {
            cdb,
            direction,
            transfer_len,
            timeout_ms,
        }
    }
}

/// Raw sense bytes returned with a command completion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SenseData {
    bytes: [u8; MAX_SENSE_LEN],
    len: u8,
}

impl SenseData {
    /// Empty sense data.
    pub const EMPTY: Self = Self {
        bytes: [0; MAX_SENSE_LEN],
        len: 0,
    };

    /// Copies at most 252 sense bytes.
    ///
    /// # Errors
    ///
    /// Returns the supplied length when it exceeds [`MAX_SENSE_LEN`].
    pub fn new(bytes: &[u8]) -> Result<Self, usize> {
        if bytes.len() > MAX_SENSE_LEN {
            return Err(bytes.len());
        }
        let mut storage = [0; MAX_SENSE_LEN];
        storage[..bytes.len()].copy_from_slice(bytes);
        let Ok(len) = u8::try_from(bytes.len()) else {
            return Err(bytes.len());
        };
        Ok(Self {
            bytes: storage,
            len,
        })
    }

    /// Returns the significant raw bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    /// Returns the fixed-format sense key, when present.
    #[must_use]
    pub fn fixed_sense_key(&self) -> Option<u8> {
        let bytes = self.as_bytes();
        let response_code = bytes.first().copied()? & 0x7f;
        if matches!(response_code, 0x70 | 0x71) && bytes.len() >= 3 {
            Some(bytes[2] & 0x0f)
        } else {
            None
        }
    }

    /// Returns the sense key from fixed or descriptor format.
    #[must_use]
    pub fn sense_key(&self) -> Option<u8> {
        let bytes = self.as_bytes();
        match bytes.first().copied()? & 0x7f {
            0x70 | 0x71 => self.fixed_sense_key(),
            0x72 | 0x73 => bytes.get(1).map(|v| v & 15),
            _ => None,
        }
    }

    /// Returns ASC and ASCQ from fixed or descriptor sense format.
    #[must_use]
    pub fn additional_sense(&self) -> Option<(u8, u8)> {
        let bytes = self.as_bytes();
        let offset = match bytes.first().copied()? & 0x7f {
            0x70 | 0x71 => 12,
            0x72 | 0x73 => 2,
            _ => return None,
        };
        Some((*bytes.get(offset)?, *bytes.get(offset + 1)?))
    }

    /// Returns the number of significant sense bytes.
    #[must_use]
    pub const fn len(&self) -> u8 {
        self.len
    }

    /// Returns whether no sense bytes were supplied.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Completion information preserved across an MMC transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MmcCompletion {
    /// Raw SCSI status byte.
    pub scsi_status: u8,
    /// Backend transport or host status, or zero when unavailable.
    pub host_status: u16,
    /// Backend driver status, or zero when unavailable.
    pub driver_status: u16,
    /// Bytes not transferred from the requested data phase.
    pub residual: u32,
    /// Backend-observed command duration in milliseconds.
    pub duration_ms: u32,
    /// Raw sense data, without interpretation by the proxy.
    pub sense: SenseData,
}

impl MmcCompletion {
    /// Returns whether every status layer reports success.
    #[must_use]
    pub const fn is_good(&self) -> bool {
        self.scsi_status == 0 && self.host_status == 0 && self.driver_status == 0
    }
}

/// Executes arbitrary MMC CDBs while preserving their raw completion details.
pub trait MmcTransport {
    /// Backend-specific transport failure.
    type Error;

    /// Media/reset generation. Change this value on an out-of-band disc change.
    fn css_media_generation(&self) -> u64 {
        0
    }

    /// Executes one request and its optional data phase.
    ///
    /// `data.len()` must equal `request.transfer_len`. For a drive-to-initiator
    /// request the backend fills the buffer; for an initiator-to-drive request
    /// it reads the buffer. Only one call may be outstanding on an instance.
    ///
    /// # Errors
    ///
    /// Returns a backend error when the command could not produce a completion.
    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error>;
}

impl<T: MmcTransport + ?Sized> MmcTransport for &mut T {
    type Error = T::Error;

    fn css_media_generation(&self) -> u64 {
        (**self).css_media_generation()
    }

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        (**self).execute(request, data)
    }
}

/// Standard command descriptor blocks used by the first drive milestone.
pub mod commands {
    use super::{Cdb, MAX_CDB_LEN};

    /// INQUIRY requesting the standard 36-byte identification response.
    #[must_use]
    pub fn inquiry() -> Cdb {
        let mut bytes = [0; MAX_CDB_LEN];
        bytes[..6].copy_from_slice(&[0x12, 0, 0, 0, 36, 0]);
        Cdb { bytes, len: 6 }
    }

    /// TEST UNIT READY.
    #[must_use]
    pub fn test_unit_ready() -> Cdb {
        Cdb {
            bytes: [0; MAX_CDB_LEN],
            len: 6,
        }
    }

    /// REQUEST SENSE requesting up to `allocation_len` fixed-format bytes.
    #[must_use]
    pub fn request_sense(allocation_len: u8) -> Cdb {
        let mut bytes = [0; MAX_CDB_LEN];
        bytes[..6].copy_from_slice(&[0x03, 0, 0, 0, allocation_len, 0]);
        Cdb { bytes, len: 6 }
    }

    /// READ CAPACITY for a multi-media drive.
    #[must_use]
    pub fn read_capacity() -> Cdb {
        let mut bytes = [0; MAX_CDB_LEN];
        bytes[0] = 0x25;
        Cdb { bytes, len: 10 }
    }

    /// READ (12) for a contiguous logical block range.
    #[must_use]
    pub fn read_12(first_lba: u32, blocks: u32) -> Cdb {
        let mut bytes = [0; MAX_CDB_LEN];
        bytes[0] = 0xa8;
        bytes[2..6].copy_from_slice(&first_lba.to_be_bytes());
        bytes[6..10].copy_from_slice(&blocks.to_be_bytes());
        Cdb { bytes, len: 12 }
    }
}

/// Parsed standard INQUIRY data needed by the MVP.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InquiryData {
    /// SCSI peripheral device type.
    pub peripheral_device_type: u8,
    /// Whether the logical unit reports removable media.
    pub removable: bool,
}

impl InquiryData {
    /// Parses the mandatory prefix of a standard 36-byte response.
    ///
    /// # Errors
    ///
    /// Returns the actual response length when it is shorter than 36 bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, usize> {
        if bytes.len() < 36 {
            return Err(bytes.len());
        }
        Ok(Self {
            peripheral_device_type: bytes[0] & 0x1f,
            removable: bytes[1] & 0x80 != 0,
        })
    }
}

/// Parsed READ CAPACITY response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadCapacity {
    /// Number of addressable logical blocks.
    pub block_count: u64,
    /// Logical block size in bytes.
    pub block_size: u32,
}

impl ReadCapacity {
    /// Parses the eight-byte multi-media response.
    ///
    /// # Errors
    ///
    /// Returns the actual response length when it is not exactly eight bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, usize> {
        let bytes: &[u8; 8] = bytes.try_into().map_err(|_| bytes.len())?;
        let last_lba = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let block_size = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Ok(Self {
            block_count: u64::from(last_lba) + 1,
            block_size,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Cdb, InquiryData, ReadCapacity, SenseData, commands};

    #[test]
    fn rejects_invalid_cdb_lengths() {
        assert_eq!(Cdb::new(&[]).unwrap_err().len, 0);
        assert_eq!(Cdb::new(&[0; 17]).unwrap_err().len, 17);
    }

    #[test]
    fn constructs_read_12_in_big_endian_order() {
        assert_eq!(
            commands::read_12(0x1234_5678, 0x0102_0304).as_bytes(),
            &[0xa8, 0, 0x12, 0x34, 0x56, 0x78, 1, 2, 3, 4, 0, 0]
        );
    }

    #[test]
    fn parses_capacity_and_inquiry_prefixes() {
        let capacity = ReadCapacity::parse(&[0, 0, 0x12, 0x33, 0, 0, 8, 0]).unwrap();
        assert_eq!(capacity.block_count, 0x1234);
        assert_eq!(capacity.block_size, 2_048);

        let mut inquiry = [0; 36];
        inquiry[0] = 5;
        inquiry[1] = 0x80;
        assert_eq!(
            InquiryData::parse(&inquiry).unwrap().peripheral_device_type,
            5
        );
        assert!(InquiryData::parse(&inquiry).unwrap().removable);
    }

    #[test]
    fn recognizes_only_fixed_format_sense() {
        let sense = SenseData::new(&[0x70, 0, 0x06]).unwrap();
        assert_eq!(sense.fixed_sense_key(), Some(6));
        assert_eq!(
            SenseData::new(&[0x72, 0x06, 0]).unwrap().fixed_sense_key(),
            None
        );
        assert_eq!(SenseData::new(&[0x70, 0]).unwrap().fixed_sense_key(), None);
    }
}
