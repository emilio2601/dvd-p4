//! Optical-drive transports: platform SCSI passthrough and ISO images.
//!
//! A device path selects kernel passthrough (`/dev/bsg/*`, `/dev/sg*`,
//! `/dev/sr*`, or `/dev/diskN`). Automatic selection uses one optical
//! `/dev/diskN` node on macOS or one `/dev/srN` node on Linux.

use std::{error::Error, ffi::OsStr, fmt, path::PathBuf};

#[cfg(target_os = "macos")]
use std::{thread, time::Duration};

#[cfg(target_os = "linux")]
use dvd_p4_linux_scsi::{LinuxScsiError, LinuxScsiTransport};
#[cfg(target_os = "macos")]
use dvd_p4_macos_scsi::{MacScsiError, MacScsiTransport};
use dvd_p4_mmc::{MmcCompletion, MmcRequest, MmcTransport};

use crate::image_drive::ImageDrive;

/// How to reach the drive, as given on the command line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DriveSpec {
    /// Select one optical drive by the platform default.
    Auto,
    /// A platform SCSI device node.
    Path(PathBuf),
    /// A read-only sector image.
    Image(PathBuf),
}

impl DriveSpec {
    /// Interprets `auto` as one optical drive, `iso:PATH` or a `.iso` path as
    /// a read-only image, and other arguments as device paths.
    ///
    /// # Errors
    ///
    /// Rejects the removed USB mass-storage drive selector.
    pub fn parse(argument: &OsStr) -> Result<Self, &'static str> {
        match argument.to_str() {
            Some(text) if text.starts_with("iso:") => Ok(Self::Image(PathBuf::from(&text[4..]))),
            Some("auto") => Ok(Self::Auto),
            Some("usb") => Err(
                "USB mass-storage drive access was removed; omit SOURCE or select a native optical drive path",
            ),
            Some(text) if text.starts_with("usb:") => {
                Err("USB mass-storage drive access was removed; select a native optical drive path")
            }
            _ => {
                let path = PathBuf::from(argument);
                if path
                    .extension()
                    .and_then(OsStr::to_str)
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("iso"))
                {
                    Ok(Self::Image(path))
                } else {
                    Ok(Self::Path(path))
                }
            }
        }
    }

    /// Opens the selected transport.
    ///
    /// # Errors
    ///
    /// Returns [`DriveOpenError`] if the native drive is absent or inaccessible.
    pub fn open(&self) -> Result<DriveTransport, DriveOpenError> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Auto => {
                let mut paths = Vec::new();
                for attempt in 0..30 {
                    paths = MacScsiTransport::optical_drives().map_err(DriveOpenError::MacScsi)?;
                    if !paths.is_empty() || attempt == 29 {
                        break;
                    }
                    // Releasing an exclusive SCSI task restarts the kernel
                    // driver. Its IOMedia node can disappear briefly.
                    thread::sleep(Duration::from_millis(100));
                }
                let path = unique_optical(paths)?;
                MacScsiTransport::open(&path)
                    .map(DriveTransport::MacScsi)
                    .map_err(DriveOpenError::MacScsi)
            }
            #[cfg(target_os = "linux")]
            Self::Auto => {
                let path =
                    unique_optical(linux_optical_paths().map_err(DriveOpenError::Discovery)?)?;
                LinuxScsiTransport::open(&path)
                    .map(DriveTransport::LinuxScsi)
                    .map_err(DriveOpenError::LinuxScsi)
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            Self::Auto => Err(DriveOpenError::UnsupportedAuto),
            Self::Image(path) => ImageDrive::open(path)
                .map(DriveTransport::Image)
                .map_err(DriveOpenError::Image),
            #[cfg(target_os = "linux")]
            Self::Path(path) => LinuxScsiTransport::open(path)
                .map(DriveTransport::LinuxScsi)
                .map_err(DriveOpenError::LinuxScsi),
            #[cfg(target_os = "macos")]
            Self::Path(path) => MacScsiTransport::open(path)
                .map(DriveTransport::MacScsi)
                .map_err(DriveOpenError::MacScsi),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            Self::Path(path) => Err(DriveOpenError::UnsupportedPath(path.clone())),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn unique_optical(mut paths: Vec<PathBuf>) -> Result<PathBuf, DriveOpenError> {
    match paths.len() {
        0 => Err(DriveOpenError::NoOpticalDrive),
        1 => Ok(paths.pop().expect("one path is present")),
        _ => Err(DriveOpenError::AmbiguousOptical(paths)),
    }
}

#[cfg(target_os = "linux")]
fn linux_optical_paths() -> std::io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir("/sys/class/block")? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.strip_prefix("sr").is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        }) {
            let path = PathBuf::from("/dev").join(name);
            if path.exists() {
                paths.push(path);
            }
        }
    }
    paths.sort();
    Ok(paths)
}

impl fmt::Display for DriveSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => formatter.write_str("auto"),
            Self::Path(path) => write!(formatter, "{}", path.display()),
            Self::Image(path) => write!(formatter, "iso:{}", path.display()),
        }
    }
}

/// Failure to open the selected drive transport.
#[derive(Debug)]
pub enum DriveOpenError {
    /// No optical drive is available.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    NoOpticalDrive,
    /// More than one optical drive is available.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    AmbiguousOptical(Vec<PathBuf>),
    /// Linux optical-drive discovery failed.
    #[cfg(target_os = "linux")]
    Discovery(std::io::Error),
    /// Image I/O or unsupported command.
    Image(std::io::Error),
    /// The Linux passthrough node could not be opened.
    #[cfg(target_os = "linux")]
    LinuxScsi(LinuxScsiError),
    /// The macOS optical drive could not be opened through `IOKit`.
    #[cfg(target_os = "macos")]
    MacScsi(MacScsiError),
    /// A device path was given on a platform without SCSI passthrough.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    UnsupportedPath(PathBuf),
    /// Automatic optical-drive discovery is unavailable on this platform.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    UnsupportedAuto,
}

impl fmt::Display for DriveOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::NoOpticalDrive => formatter.write_str("no optical drive found"),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::AmbiguousOptical(paths) => {
                write!(
                    formatter,
                    "more than one optical drive found; select a path:"
                )?;
                for path in paths {
                    write!(formatter, " {}", path.display())?;
                }
                Ok(())
            }
            #[cfg(target_os = "linux")]
            Self::Discovery(error) => write!(formatter, "optical-drive discovery: {error}"),
            Self::Image(error) => write!(formatter, "image drive: {error}"),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(error) => write!(formatter, "{error}"),
            #[cfg(target_os = "macos")]
            Self::MacScsi(error) => write!(formatter, "{error}"),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            Self::UnsupportedPath(path) => write!(
                formatter,
                "{} is a device path but native SCSI passthrough is available only on Linux and macOS; select an image with iso:PATH",
                path.display()
            ),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            Self::UnsupportedAuto => formatter.write_str("automatic optical-drive discovery is available only on Linux and macOS; select an image with iso:PATH"),
        }
    }
}

impl Error for DriveOpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::NoOpticalDrive | Self::AmbiguousOptical(_) => None,
            #[cfg(target_os = "linux")]
            Self::Discovery(error) => Some(error),
            Self::Image(error) => Some(error),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(error) => Some(error),
            #[cfg(target_os = "macos")]
            Self::MacScsi(error) => Some(error),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            Self::UnsupportedPath(_) => None,
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            Self::UnsupportedAuto => None,
        }
    }
}

/// One open drive transport.
#[derive(Debug)]
pub enum DriveTransport {
    /// Read-only image with 2048-byte sectors.
    Image(ImageDrive),
    /// Kernel SG v3 or BSG v4 passthrough.
    #[cfg(target_os = "linux")]
    LinuxScsi(LinuxScsiTransport),
    /// Native macOS `IOKit` SCSI task passthrough.
    #[cfg(target_os = "macos")]
    MacScsi(MacScsiTransport),
}

impl DriveTransport {
    /// Describes the transport in use.
    #[must_use]
    pub fn description(&self) -> String {
        match self {
            Self::Image(_) => "read-only ISO image".to_owned(),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(transport) => format!("linux {:?}", transport.abi()),
            #[cfg(target_os = "macos")]
            Self::MacScsi(transport) => format!("macOS IOKit /dev/{}", transport.bsd_name()),
        }
    }
}

/// Backend failure of whichever transport is open.
#[derive(Debug)]
pub enum DriveError {
    /// Image I/O or unsupported command.
    Image(std::io::Error),
    /// Linux passthrough failure.
    #[cfg(target_os = "linux")]
    LinuxScsi(LinuxScsiError),
    /// Native macOS SCSI task failure.
    #[cfg(target_os = "macos")]
    MacScsi(MacScsiError),
}

impl fmt::Display for DriveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Image(error) => write!(formatter, "image drive: {error}"),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(error) => write!(formatter, "{error}"),
            #[cfg(target_os = "macos")]
            Self::MacScsi(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for DriveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Image(error) => Some(error),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(error) => Some(error),
            #[cfg(target_os = "macos")]
            Self::MacScsi(error) => Some(error),
        }
    }
}

impl MmcTransport for DriveTransport {
    type Error = DriveError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        match self {
            Self::Image(transport) => transport.execute(request, data).map_err(DriveError::Image),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(transport) => transport
                .execute(request, data)
                .map_err(DriveError::LinuxScsi),
            #[cfg(target_os = "macos")]
            Self::MacScsi(transport) => transport
                .execute(request, data)
                .map_err(DriveError::MacScsi),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsStr, path::PathBuf};

    use super::DriveSpec;

    #[test]
    fn drive_spec_parses_paths_and_rejects_usb_sources() {
        assert_eq!(
            DriveSpec::parse(OsStr::new("/dev/bsg/1:0:0:0")),
            Ok(DriveSpec::Path(PathBuf::from("/dev/bsg/1:0:0:0")))
        );
        assert_eq!(DriveSpec::parse(OsStr::new("auto")), Ok(DriveSpec::Auto));
        assert!(DriveSpec::parse(OsStr::new("usb")).is_err());
        assert!(DriveSpec::parse(OsStr::new("usb:0e8d:1887")).is_err());
        assert!(DriveSpec::parse(OsStr::new("usb:x")).is_err());
        assert_eq!(
            DriveSpec::parse(OsStr::new("iso:/tmp/test.iso")),
            Ok(DriveSpec::Image(PathBuf::from("/tmp/test.iso")))
        );
        assert_eq!(
            DriveSpec::parse(OsStr::new("/tmp/test.ISO")),
            Ok(DriveSpec::Image(PathBuf::from("/tmp/test.ISO")))
        );
        assert_eq!(
            DriveSpec::parse(OsStr::new("disc.iso")),
            Ok(DriveSpec::Image(PathBuf::from("disc.iso")))
        );
    }

    #[test]
    fn automatic_drive_selection_rejects_multiple_matches() {
        use super::{DriveOpenError, unique_optical};

        assert_eq!(
            unique_optical(vec![PathBuf::from("/dev/sr0")]).unwrap(),
            PathBuf::from("/dev/sr0")
        );
        assert!(matches!(
            unique_optical(vec![PathBuf::from("/dev/sr0"), PathBuf::from("/dev/sr1")]),
            Err(DriveOpenError::AmbiguousOptical(_))
        ));
    }
}
