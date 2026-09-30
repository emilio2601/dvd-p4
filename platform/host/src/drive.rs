//! Optical-drive transports: Linux SCSI passthrough and USB Bulk-Only.
//!
//! A device path selects the kernel passthrough (`/dev/bsg/*`, `/dev/sg*`,
//! `/dev/sr*`), which stays the Linux default. A `usb` selector claims the
//! drive's mass-storage interface directly and works on Linux and, where the
//! operating system does not bind its own driver, on macOS.

use std::{error::Error, ffi::OsStr, fmt, path::PathBuf};

#[cfg(target_os = "linux")]
use dvd_p4_linux_scsi::{LinuxScsiError, LinuxScsiTransport};
use dvd_p4_mmc::{MmcCompletion, MmcRequest, MmcTransport};
use dvd_p4_usb_bot::{TransportFault, UsbBotError, UsbBotOpenError, UsbBotTransport};

use crate::image_drive::ImageDrive;
use crate::usb::{self, UsbFindError, UsbSelector, UsbSelectorError};

/// How to reach the drive, as given on the command line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DriveSpec {
    /// A Linux SCSI device node.
    Path(PathBuf),
    /// A read-only sector image.
    Image(PathBuf),
    /// A USB selector; without identifiers, an unambiguous Bulk-Only device.
    Usb(UsbSelector),
}

impl DriveSpec {
    /// Interprets `usb`, `usb:VVVV:PPPP[:SERIAL]` as a USB selector and any
    /// `iso:PATH` or a path ending in `.iso` as a read-only image, and other
    /// arguments as device paths.
    ///
    /// # Errors
    ///
    /// Returns the selector error for a malformed `usb:` argument.
    pub fn parse(argument: &OsStr) -> Result<Self, UsbSelectorError> {
        match argument.to_str() {
            Some(text) if text.starts_with("iso:") => Ok(Self::Image(PathBuf::from(&text[4..]))),
            Some(text) if UsbSelector::is_selector(text) => UsbSelector::parse(text).map(Self::Usb),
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
    /// Returns [`DriveOpenError`]: a path on a platform without SCSI
    /// passthrough, an absent USB device, or a mass-storage interface that
    /// cannot be claimed.
    pub fn open(&self) -> Result<DriveTransport, DriveOpenError> {
        match self {
            Self::Image(path) => ImageDrive::open(path)
                .map(DriveTransport::Image)
                .map_err(DriveOpenError::Image),
            #[cfg(target_os = "linux")]
            Self::Path(path) => LinuxScsiTransport::open(path)
                .map(DriveTransport::LinuxScsi)
                .map_err(DriveOpenError::LinuxScsi),
            #[cfg(not(target_os = "linux"))]
            Self::Path(path) => Err(DriveOpenError::UnsupportedPath(path.clone())),
            Self::Usb(selector) => open_usb_drive(selector).map(DriveTransport::UsbBot),
        }
    }
}

fn open_usb_drive(selector: &UsbSelector) -> Result<UsbBotTransport, DriveOpenError> {
    let devices = usb::list_devices().map_err(DriveOpenError::Find)?;
    let candidates: Vec<_> = devices
        .iter()
        .filter(|info| {
            selector.matches(info) && UsbBotTransport::bulk_only_interface(info).is_some()
        })
        .map(|info| (usb::describe(info), info.clone()))
        .collect();
    if candidates.is_empty() {
        return Err(DriveOpenError::Find(UsbFindError::NotFound {
            role: "drive",
            selector: selector.clone(),
            connected: devices.iter().map(usb::describe).collect(),
        }));
    }

    let (description, info) = choose_unique_drive(candidates)?;
    eprintln!("USB drive candidate: {description}");
    UsbBotTransport::open(&info).map_err(DriveOpenError::UsbBot)
}

fn choose_unique_drive<T>(mut candidates: Vec<(String, T)>) -> Result<(String, T), DriveOpenError> {
    if candidates.len() > 1 {
        return Err(DriveOpenError::AmbiguousUsb(
            candidates
                .into_iter()
                .map(|(description, _)| description)
                .collect(),
        ));
    }
    Ok(candidates.pop().expect("candidate list is not empty"))
}

impl fmt::Display for DriveSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => write!(formatter, "{}", path.display()),
            Self::Image(path) => write!(formatter, "iso:{}", path.display()),
            Self::Usb(selector) => write!(formatter, "{selector}"),
        }
    }
}

/// Failure to open the selected drive transport.
#[derive(Debug)]
pub enum DriveOpenError {
    /// Image I/O or unsupported command.
    Image(std::io::Error),
    /// The Linux passthrough node could not be opened.
    #[cfg(target_os = "linux")]
    LinuxScsi(LinuxScsiError),
    /// A device path was given on a platform without SCSI passthrough.
    #[cfg(not(target_os = "linux"))]
    UnsupportedPath(PathBuf),
    /// No connected USB device matched.
    Find(UsbFindError),
    /// More than one USB mass-storage device matched.
    AmbiguousUsb(Vec<String>),
    /// The Bulk-Only interface could not be claimed or opened.
    UsbBot(UsbBotOpenError),
}

impl fmt::Display for DriveOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Image(error) => write!(formatter, "image drive: {error}"),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(error) => write!(formatter, "{error}"),
            #[cfg(not(target_os = "linux"))]
            Self::UnsupportedPath(path) => write!(
                formatter,
                "{} is a device path but SCSI passthrough exists only on Linux; select the \
                 drive with usb or usb:VVVV:PPPP, or select an image with iso:PATH",
                path.display()
            ),
            Self::Find(error) => write!(formatter, "{error}"),
            Self::AmbiguousUsb(drives) => {
                write!(
                    formatter,
                    "more than one USB mass-storage device matches; select the DVD drive with usb:VVVV:PPPP[:SERIAL] or a device path:"
                )?;
                for drive in drives {
                    write!(formatter, " [{drive}]")?;
                }
                Ok(())
            }
            Self::UsbBot(error) => write!(formatter, "USB Bulk-Only drive: {error}"),
        }
    }
}

impl Error for DriveOpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Image(error) => Some(error),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(error) => Some(error),
            #[cfg(not(target_os = "linux"))]
            Self::UnsupportedPath(_) => None,
            Self::Find(error) => Some(error),
            Self::AmbiguousUsb(_) => None,
            Self::UsbBot(error) => Some(error),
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
    /// Bulk-Only Transport on the claimed USB interface.
    UsbBot(UsbBotTransport),
}

impl DriveTransport {
    /// Describes the transport in use.
    #[must_use]
    pub fn description(&self) -> String {
        match self {
            Self::Image(_) => "read-only ISO image".to_owned(),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(transport) => format!("linux {:?}", transport.abi()),
            Self::UsbBot(transport) => transport.description().to_owned(),
        }
    }

    /// Returns the transport fault behind the last nonzero host status, when
    /// the backend records one.
    #[must_use]
    pub fn last_fault(&self) -> Option<TransportFault> {
        match self {
            Self::Image(_) => None,
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(_) => None,
            Self::UsbBot(transport) => transport.last_fault(),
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
    /// USB Bulk-Only failure.
    UsbBot(UsbBotError),
}

impl fmt::Display for DriveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Image(error) => write!(formatter, "image drive: {error}"),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(error) => write!(formatter, "{error}"),
            Self::UsbBot(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for DriveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Image(error) => Some(error),
            #[cfg(target_os = "linux")]
            Self::LinuxScsi(error) => Some(error),
            Self::UsbBot(error) => Some(error),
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
            Self::UsbBot(transport) => transport.execute(request, data).map_err(DriveError::UsbBot),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsStr, path::PathBuf};

    use super::DriveSpec;
    use crate::usb::UsbSelector;

    #[test]
    fn drive_spec_parses_paths_and_selectors_without_default_ids() {
        assert_eq!(
            DriveSpec::parse(OsStr::new("/dev/bsg/1:0:0:0")),
            Ok(DriveSpec::Path(PathBuf::from("/dev/bsg/1:0:0:0")))
        );
        assert_eq!(
            DriveSpec::parse(OsStr::new("usb")),
            Ok(DriveSpec::Usb(UsbSelector::default()))
        );
        assert_eq!(
            DriveSpec::parse(OsStr::new("usb:0e8d:1887"))
                .unwrap()
                .to_string(),
            "usb:0e8d:1887"
        );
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
        use super::{DriveOpenError, choose_unique_drive};

        assert_eq!(
            choose_unique_drive(vec![("candidate".into(), 7)])
                .unwrap()
                .1,
            7
        );
        assert!(matches!(
            choose_unique_drive(vec![("candidate-a".into(), 1), ("candidate-b".into(), 2)]),
            Err(DriveOpenError::AmbiguousUsb(_))
        ));
    }
}
