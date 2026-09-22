use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use dvd_p4_media_io::{BlockDevice, DVD_SECTOR_SIZE};

const SECTOR_BYTES: usize = 2_048;

pub(crate) struct FileBlockDevice {
    file: File,
    blocks: u64,
}

impl FileBlockDevice {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        // Linux reports a block device's metadata length as zero. Seeking to
        // the end obtains its capacity without reading or copying the disc.
        let length = file.seek(SeekFrom::End(0))?;
        if length == 0 || !length.is_multiple_of(u64::from(DVD_SECTOR_SIZE)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "disc or image must contain whole 2048-byte sectors",
            ));
        }
        Ok(Self {
            file,
            blocks: length / u64::from(DVD_SECTOR_SIZE),
        })
    }
}

impl BlockDevice for FileBlockDevice {
    type Error = io::Error;

    fn block_size(&self) -> u32 {
        DVD_SECTOR_SIZE
    }

    fn block_count(&self) -> Option<u64> {
        Some(self.blocks)
    }

    fn read_exact_blocks(&mut self, first_lba: u64, dst: &mut [u8]) -> Result<(), Self::Error> {
        if !dst.len().is_multiple_of(SECTOR_BYTES) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "read length is not sector-aligned",
            ));
        }
        let offset = first_lba
            .checked_mul(u64::from(DVD_SECTOR_SIZE))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(dst)
    }
}
