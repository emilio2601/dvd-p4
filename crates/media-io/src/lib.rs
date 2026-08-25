#![no_std]
#![doc = "Portable input contracts for the DVD-P4 media stack."]

/// The logical sector size used by DVD-ROM and DVD-Video data.
pub const DVD_SECTOR_SIZE: u32 = 2_048;

/// A sequential byte source. `Ok(0)` denotes end of input.
pub trait ByteSource {
    /// Backend-specific error.
    type Error;

    /// Reads up to `dst.len()` bytes.
    ///
    /// # Errors
    ///
    /// Returns a backend-specific error when bytes cannot be read.
    fn read(&mut self, dst: &mut [u8]) -> Result<usize, Self::Error>;
}

/// Random-access byte reads from a finite or streaming object.
pub trait ReadAt {
    /// Backend-specific error.
    type Error;

    /// Returns the known byte length, if available.
    fn len(&self) -> Option<u64>;

    /// Returns whether the source is known to contain no bytes.
    fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// Fills `dst` from the exact byte offset or returns an error.
    ///
    /// # Errors
    ///
    /// Returns a backend-specific error for a short, out-of-range, or failed
    /// read.
    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Self::Error>;
}

/// Random-access reads in whole logical blocks.
pub trait BlockDevice {
    /// Backend-specific error.
    type Error;

    /// Logical block size in bytes.
    fn block_size(&self) -> u32;

    /// Known number of addressable logical blocks, if available.
    fn block_count(&self) -> Option<u64>;

    /// Reads whole blocks beginning at `first_lba`.
    ///
    /// `dst.len()` must be a multiple of [`Self::block_size`]. An empty buffer is
    /// a successful no-op. Backends must reject out-of-range and partial reads.
    ///
    /// # Errors
    ///
    /// Returns a backend-specific error when the request is invalid or cannot be
    /// completed in full.
    fn read_exact_blocks(&mut self, first_lba: u64, dst: &mut [u8]) -> Result<(), Self::Error>;
}

/// Error returned when a device cannot be viewed as DVD-sized sectors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotDvdSectorSize {
    /// Actual logical block size reported by the device.
    pub actual: u32,
}

/// A checked wrapper guaranteeing 2048-byte logical sectors.
#[derive(Debug)]
pub struct DvdSectorDevice<D> {
    inner: D,
}

impl<D: BlockDevice> DvdSectorDevice<D> {
    /// Wraps `inner` if it reports the DVD logical sector size.
    ///
    /// # Errors
    ///
    /// Returns [`NotDvdSectorSize`] when the backend does not use 2048-byte
    /// logical blocks.
    pub fn new(inner: D) -> Result<Self, NotDvdSectorSize> {
        let actual = inner.block_size();
        if actual == DVD_SECTOR_SIZE {
            Ok(Self { inner })
        } else {
            Err(NotDvdSectorSize { actual })
        }
    }

    /// Returns the wrapped backend.
    pub fn into_inner(self) -> D {
        self.inner
    }
}

impl<D: BlockDevice> BlockDevice for DvdSectorDevice<D> {
    type Error = D::Error;

    fn block_size(&self) -> u32 {
        DVD_SECTOR_SIZE
    }

    fn block_count(&self) -> Option<u64> {
        self.inner.block_count()
    }

    fn read_exact_blocks(&mut self, first_lba: u64, dst: &mut [u8]) -> Result<(), Self::Error> {
        self.inner.read_exact_blocks(first_lba, dst)
    }
}

#[cfg(test)]
mod tests {
    use super::{BlockDevice, DVD_SECTOR_SIZE, DvdSectorDevice};

    #[derive(Debug)]
    struct FakeDevice(u32);

    impl BlockDevice for FakeDevice {
        type Error = ();

        fn block_size(&self) -> u32 {
            self.0
        }

        fn block_count(&self) -> Option<u64> {
            Some(1)
        }

        fn read_exact_blocks(&mut self, _: u64, _: &mut [u8]) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    #[test]
    fn dvd_wrapper_accepts_2048_byte_blocks() {
        assert!(DvdSectorDevice::new(FakeDevice(DVD_SECTOR_SIZE)).is_ok());
    }

    #[test]
    fn dvd_wrapper_rejects_other_block_sizes() {
        let error = DvdSectorDevice::new(FakeDevice(512)).unwrap_err();
        assert_eq!(error.actual, 512);
    }
}
