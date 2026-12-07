//! Host block devices for ISO files and optical drives.
use std::error::Error;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use dvd_p4_host::drive::{DriveSpec, DriveTransport};
use dvd_p4_media_io::{BlockDevice, DVD_SECTOR_SIZE};
use dvd_p4_mmc::{DvdMmcDevice, MmcTransport};

pub(crate) const CSS_DISC_KEY_ERROR: &str = "drive read: CssDiscKey";
const SECTOR_BYTES: usize = 2_048;

pub(crate) enum DvdBlockDevice {
    Image(Box<FileBlockDevice>),
    Drive(Box<DvdMmcDevice<DriveTransport>>, Option<u64>),
}

impl DvdBlockDevice {
    pub(crate) fn player_region(&mut self, preferred: u8) -> io::Result<u8> {
        match self {
            Self::Image(_) => Ok(preferred),
            Self::Drive(drive, _) => {
                dvd_p4_mmc::css::player_region(drive.transport_mut(), preferred)
                    .map_err(|error| io::Error::other(format!("DVD region check: {error:?}")))
            }
        }
    }

    pub(crate) fn register_css_scope(
        &mut self,
        scope: u8,
        files: &[dvd_p4_udf::UdfFile],
    ) -> io::Result<()> {
        if let Self::Drive(drive, generation) = self {
            if Some(drive.transport_mut().css_media_generation()) != *generation {
                return Err(io::Error::other("DVD disc changed; reopen playback"));
            }
            let ranges: Vec<_> = files
                .iter()
                .map(|file| {
                    let start = u64::from(file.first_lba.0);
                    (start, start + u64::from(file.extent_blocks()))
                })
                .collect();
            drive
                .set_css_scope(scope, &ranges)
                .map_err(|error| io::Error::other(format!("CSS VOB extents: {error:?}")))?;
        }
        Ok(())
    }

    pub(crate) fn open(source: &DriveSpec) -> Result<Self, Box<dyn Error>> {
        match source {
            DriveSpec::Image(path) => Ok(Self::Image(Box::new(FileBlockDevice::open(path)?))),
            DriveSpec::Auto | DriveSpec::Path(_) => {
                let mut drive = DvdMmcDevice::probe(source.open()?)
                    .map_err(|error| io::Error::other(format!("drive probe: {error:?}")))?;
                drive
                    .configure_css(
                        &std::env::var("DVD_P4_CSS_TITLE_KEYS").unwrap_or_default(),
                        std::env::var("DVD_P4_CSS_DISC_KEY").ok().as_deref(),
                        std::env::var("DVD_P4_CSS_PLAYER_KEY").ok().as_deref(),
                    )
                    .map_err(|error| io::Error::other(format!("CSS configuration: {error:?}")))?;
                let generation = drive.transport_mut().css_media_generation();
                Ok(Self::Drive(Box::new(drive), Some(generation)))
            }
        }
    }
}

impl DvdBlockDevice {
    pub(crate) fn media_generation(&mut self) -> io::Result<u64> {
        match self {
            Self::Image(_) => Ok(0),
            Self::Drive(device, generation) => {
                let current = device.transport_mut().css_media_generation();
                if Some(current) != *generation {
                    return Err(io::Error::other("DVD disc changed; reopen playback"));
                }
                Ok(current)
            }
        }
    }
}

impl BlockDevice for DvdBlockDevice {
    type Error = io::Error;

    fn block_size(&self) -> u32 {
        match self {
            Self::Image(device) => device.block_size(),
            Self::Drive(device, _) => device.block_size(),
        }
    }

    fn block_count(&self) -> Option<u64> {
        match self {
            Self::Image(device) => device.block_count(),
            Self::Drive(device, _) => device.block_count(),
        }
    }

    fn read_exact_blocks(&mut self, first_lba: u64, dst: &mut [u8]) -> Result<(), Self::Error> {
        match self {
            Self::Image(device) => device.read_exact_blocks(first_lba, dst),
            Self::Drive(device, generation) => {
                if Some(device.transport_mut().css_media_generation()) != *generation {
                    return Err(io::Error::other("DVD disc changed; reopen playback"));
                }
                let result = device.read_exact_blocks(first_lba, dst);
                if matches!(&result, Err(dvd_p4_mmc::MmcDeviceError::Transport(_)))
                    || matches!(&result, Err(dvd_p4_mmc::MmcDeviceError::Command(failure))
                        if failure.sense_key == Some(6) || failure.host_status != 0 || failure.driver_status != 0)
                {
                    *generation = None;
                }
                if Some(device.transport_mut().css_media_generation()) != *generation {
                    return Err(io::Error::other("DVD disc changed; reopen playback"));
                }
                result.map_err(|error| match error {
                    dvd_p4_mmc::MmcDeviceError::CssDiscKey => io::Error::other(format!(
                        "{CSS_DISC_KEY_ERROR}. This DVD requires a valid CSS key. Configure \
                         DVD_P4_CSS_PLAYER_KEY, DVD_P4_CSS_DISC_KEY, or matching \
                         DVD_P4_CSS_TITLE_KEYS in the player environment and restart playback."
                    )),
                    other => io::Error::other(format!("drive read: {other:?}")),
                })
            }
        }
    }
}

pub(crate) struct FileBlockDevice {
    file: File,
    blocks: u64,
    css_keys: dvd_p4_css::KeyCache<64>,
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
        let mut css_keys = dvd_p4_css::KeyCache::new(0);
        css_keys
            .supply(&std::env::var("DVD_P4_CSS_TITLE_KEYS").unwrap_or_default())
            .map_err(|error| io::Error::other(format!("CSS configuration: {error:?}")))?;
        Ok(Self {
            css_keys,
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
        self.file.read_exact(dst)?;
        self.css_keys.decrypt(first_lba, dst).map_err(|error| {
            io::Error::other(format!(
                "CSS image read: {error:?}; encrypted ISOs require supplied title keys"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_drive_read_requires_reopening_before_reusing_metadata() {
        let path =
            std::env::temp_dir().join(format!("dvd-p4-source-change-{}.iso", std::process::id()));
        let bytes = vec![0x5a; 3 * SECTOR_BYTES];
        std::fs::write(&path, &bytes).unwrap();
        let source = DriveSpec::Image(path.clone());
        let mut drive = DvdBlockDevice::Drive(
            Box::new(DvdMmcDevice::probe(source.open().unwrap()).unwrap()),
            Some(0),
        );
        let mut sector = [0; SECTOR_BYTES];
        drive.read_exact_blocks(1, &mut sector).unwrap();
        std::fs::write(&path, []).unwrap();
        assert!(
            drive
                .read_exact_blocks(1, &mut sector)
                .unwrap_err()
                .to_string()
                .contains("reopen playback")
        );
        std::fs::write(&path, &bytes).unwrap();
        assert!(
            drive
                .read_exact_blocks(1, &mut sector)
                .unwrap_err()
                .to_string()
                .contains("reopen playback")
        );
        let mut reopened = DvdBlockDevice::Drive(
            Box::new(DvdMmcDevice::probe(source.open().unwrap()).unwrap()),
            Some(0),
        );
        reopened.read_exact_blocks(1, &mut sector).unwrap();
        assert_eq!(sector, [0x5a; SECTOR_BYTES]);
        drop(drive);
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn image_and_mmc_block_paths_read_the_same_sector() {
        let path = std::env::temp_dir().join(format!(
            "dvd-p4-source-{}-{}.iso",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let mut bytes = vec![0_u8; 257 * SECTOR_BYTES];
        bytes[256 * SECTOR_BYTES..][..SECTOR_BYTES].fill(0x5a);
        std::fs::write(&path, bytes).unwrap();

        let source = DriveSpec::Image(path.clone());
        let mut image = DvdBlockDevice::open(&source).unwrap();
        let drive = DvdMmcDevice::probe(source.open().unwrap()).unwrap();
        let mut mmc = DvdBlockDevice::Drive(Box::new(drive), Some(0));
        let mut image_sector = [0_u8; SECTOR_BYTES];
        let mut drive_sector = [0_u8; SECTOR_BYTES];
        image.read_exact_blocks(256, &mut image_sector).unwrap();
        mmc.read_exact_blocks(256, &mut drive_sector).unwrap();
        assert_eq!(image_sector, drive_sector);
        assert_eq!(drive_sector, [0x5a; SECTOR_BYTES]);

        drop(image);
        drop(mmc);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod css_tests {
    use super::*;
    #[test]
    fn encrypted_iso_requires_a_supplied_key_and_covers_reverse_reads() {
        let path =
            std::env::temp_dir().join(format!("dvd-p4-css-source-{}.iso", std::process::id()));
        let encrypted = include_bytes!("../../../crates/css/tests/fixtures/sector.css");
        std::fs::write(&path, [encrypted.as_slice(); 3].concat()).unwrap();
        let mut image = FileBlockDevice {
            file: File::open(&path).unwrap(),
            blocks: 3,
            css_keys: dvd_p4_css::KeyCache::new(0),
        };
        let mut sector = [0; 2048];
        let error = image.read_exact_blocks(0, &mut sector).unwrap_err();
        assert!(error.to_string().contains("supplied title keys"));
        image.css_keys.supply("0-3:123456789a").unwrap();
        for lba in [2, 0, 1] {
            image.read_exact_blocks(lba, &mut sector).unwrap();
            assert_eq!(
                sector,
                *include_bytes!("../../../crates/css/tests/fixtures/sector.clear")
            );
        }
        drop(image);
        std::fs::remove_file(path).unwrap();
    }
}
