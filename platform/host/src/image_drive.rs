//! Read-only image adapter for the project's MMC command subset.
//! Sources: docs/COMPANION.md, MMC-6 rev 2g clauses 6.8, 6.15, 6.18,
//! and 6.44. This adapter does not emulate a complete optical drive.
use dvd_p4_mmc::{DataDirection, MmcCompletion, MmcRequest, MmcTransport, SenseData};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

const BLOCK_BYTES: u64 = 2048;

/// A fixed-size image opened without write access. Reads use bounded caller storage.
#[derive(Debug)]
pub struct ImageDrive<R = File> {
    reader: R,
    blocks: u32,
}

impl ImageDrive<File> {
    /// Opens a nonempty regular image with whole 2048-byte sectors.
    /// # Errors
    /// Rejects I/O errors, partial sectors, and capacities outside READ CAPACITY.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(invalid("image must be a regular file"));
        }
        Self::from_reader(file, metadata.len())
    }
}
impl<R> ImageDrive<R> {
    fn from_reader(reader: R, bytes: u64) -> io::Result<Self> {
        if bytes == 0 || !bytes.is_multiple_of(BLOCK_BYTES) {
            return Err(invalid("image must contain whole 2048-byte sectors"));
        }
        let blocks = u32::try_from(bytes / BLOCK_BYTES)
            .map_err(|_| invalid("image exceeds supported capacity"))?;
        Ok(Self { reader, blocks })
    }
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
impl<R: Read + Seek> MmcTransport for ImageDrive<R> {
    type Error = io::Error;
    fn execute(&mut self, request: MmcRequest, data: &mut [u8]) -> io::Result<MmcCompletion> {
        if usize::try_from(request.transfer_len).ok() != Some(data.len()) {
            return Err(invalid("image transfer length mismatch"));
        }
        let cdb = request.cdb.as_bytes();
        match cdb {
            [0, 0, 0, 0, 0, 0] if request.direction == DataDirection::None && data.is_empty() => {}
            [0x12, 0, 0, 0, 36, 0]
                if request.direction == DataDirection::FromDrive && data.len() == 36 =>
            {
                data.fill(0);
                data[..5].copy_from_slice(&[5, 0x80, 5, 2, 31]);
                data[8..16].copy_from_slice(b"DVDP4   ");
                data[16..32].copy_from_slice(b"ISO IMAGE       ");
                data[32..36].copy_from_slice(b"0001");
            }
            [0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0]
                if request.direction == DataDirection::FromDrive && data.len() == 8 =>
            {
                data[..4].copy_from_slice(&(self.blocks - 1).to_be_bytes());
                data[4..].copy_from_slice(&2048_u32.to_be_bytes());
            }
            [
                0xa8,
                0,
                lba3,
                lba2,
                lba1,
                lba0,
                count3,
                count2,
                count1,
                count0,
                0,
                0,
            ] if request.direction == DataDirection::FromDrive => {
                let first = u32::from_be_bytes([*lba3, *lba2, *lba1, *lba0]);
                let count = u32::from_be_bytes([*count3, *count2, *count1, *count0]);
                if u64::from(count) * BLOCK_BYTES != u64::from(request.transfer_len)
                    || u64::from(first) + u64::from(count) > u64::from(self.blocks)
                {
                    return Err(invalid("image read outside capacity or transfer length"));
                }
                self.reader
                    .seek(SeekFrom::Start(u64::from(first) * BLOCK_BYTES))?;
                self.reader.read_exact(data)?;
            }
            _ => {
                return Err(invalid(
                    "unsupported image command, flags, or data direction",
                ));
            }
        }
        Ok(MmcCompletion {
            scsi_status: 0,
            host_status: 0,
            driver_status: 0,
            residual: 0,
            duration_ms: 0,
            sense: SenseData::EMPTY,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_mmc::{Cdb, DvdMmcDevice};
    use std::io::Cursor;
    fn request(bytes: &[u8], direction: DataDirection, length: u32) -> MmcRequest {
        MmcRequest::new(Cdb::new(bytes).unwrap(), direction, length, 1000)
    }
    #[test]
    fn image_probe_and_exact_boundary_reads() {
        let mut bytes = vec![0x19; 2048];
        bytes.extend([0x63; 2048]);
        let mut drive = ImageDrive::from_reader(Cursor::new(bytes), 4096).unwrap();
        let mut capacity = [0; 8];
        drive
            .execute(
                request(
                    &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                    DataDirection::FromDrive,
                    8,
                ),
                &mut capacity,
            )
            .unwrap();
        assert_eq!(capacity, [0, 0, 0, 1, 0, 0, 8, 0]);
        let mut sector = [0; 2048];
        drive
            .execute(
                request(
                    &[0xa8, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0],
                    DataDirection::FromDrive,
                    2048,
                ),
                &mut sector,
            )
            .unwrap();
        assert_eq!(sector, [0x63; 2048]);
        DvdMmcDevice::probe(drive).unwrap();
    }
    #[test]
    fn image_rejects_invalid_reads_and_writes_without_mutation() {
        let mut drive = ImageDrive::from_reader(Cursor::new(vec![7; 2048]), 2048).unwrap();
        for (cdb, direction, length) in [
            (
                vec![0xa8, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0],
                DataDirection::FromDrive,
                2048,
            ),
            (
                vec![0xa8, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0],
                DataDirection::FromDrive,
                2048,
            ),
            (vec![0xa8, 0], DataDirection::FromDrive, 2048),
            (
                vec![0x2a, 0, 0, 0, 0, 0, 0, 0, 1, 0],
                DataDirection::ToDrive,
                2048,
            ),
            (
                vec![0xa8, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0],
                DataDirection::FromDrive,
                1,
            ),
        ] {
            let mut data = [0x55; 2048];
            assert!(
                drive
                    .execute(request(&cdb, direction, length), &mut data)
                    .is_err()
            );
            assert_eq!(data, [0x55; 2048]);
            assert_eq!(drive.reader.get_ref(), &[7; 2048]);
        }
        for bytes in [0, 1, 2049, (u64::from(u32::MAX) + 1) * 2048] {
            assert!(ImageDrive::from_reader(Cursor::new(Vec::<u8>::new()), bytes).is_err());
        }
    }
}
