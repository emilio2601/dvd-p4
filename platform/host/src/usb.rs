//! USB device selection shared by the link and drive backends.

use std::{error::Error, fmt};

use nusb::{DeviceInfo, MaybeFuture};

/// Device selector written as `usb`, `usb:VVVV:PPPP`, or
/// `usb:VVVV:PPPP:SERIAL` with hexadecimal vendor and product identifiers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsbSelector {
    /// `idVendor` to match, or any.
    pub vendor_id: Option<u16>,
    /// `idProduct` to match, or any.
    pub product_id: Option<u16>,
    /// `iSerialNumber` string to match, or any.
    pub serial_number: Option<String>,
}

/// Text that is not a valid selector.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsbSelectorError(String);

impl fmt::Display for UsbSelectorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid USB selector {:?}; expected usb, usb:VVVV:PPPP, or usb:VVVV:PPPP:SERIAL",
            self.0
        )
    }
}

impl Error for UsbSelectorError {}

impl UsbSelector {
    /// Reports whether a command-line argument is a USB selector rather than
    /// a device path.
    #[must_use]
    pub fn is_selector(text: &str) -> bool {
        text == "usb" || text.starts_with("usb:")
    }

    /// Parses a selector.
    ///
    /// # Errors
    ///
    /// Returns the text when it does not follow the selector grammar.
    pub fn parse(text: &str) -> Result<Self, UsbSelectorError> {
        let invalid = || UsbSelectorError(text.to_owned());
        let rest = text.strip_prefix("usb").ok_or_else(invalid)?;
        if rest.is_empty() {
            return Ok(Self::default());
        }
        let rest = rest.strip_prefix(':').ok_or_else(invalid)?;
        let mut parts = rest.splitn(3, ':');
        let mut hex = || {
            parts
                .next()
                .and_then(|part| u16::from_str_radix(part, 16).ok())
                .ok_or_else(invalid)
        };
        let vendor_id = hex()?;
        let product_id = hex()?;
        let serial_number = parts.next().filter(|serial| !serial.is_empty());
        Ok(Self {
            vendor_id: Some(vendor_id),
            product_id: Some(product_id),
            serial_number: serial_number.map(str::to_owned),
        })
    }

    /// Fills an unspecified vendor and product pair with defaults.
    #[must_use]
    pub fn with_default_ids(mut self, vendor_id: u16, product_id: u16) -> Self {
        if self.vendor_id.is_none() && self.product_id.is_none() {
            self.vendor_id = Some(vendor_id);
            self.product_id = Some(product_id);
        }
        self
    }

    /// Reports whether an enumerated device satisfies every specified field.
    #[must_use]
    pub fn matches(&self, info: &DeviceInfo) -> bool {
        self.vendor_id.is_none_or(|id| info.vendor_id() == id)
            && self.product_id.is_none_or(|id| info.product_id() == id)
            && self
                .serial_number
                .as_deref()
                .is_none_or(|serial| info.serial_number() == Some(serial))
    }
}

impl fmt::Display for UsbSelector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("usb")?;
        if let (Some(vendor_id), Some(product_id)) = (self.vendor_id, self.product_id) {
            write!(formatter, ":{vendor_id:04x}:{product_id:04x}")?;
            if let Some(serial) = &self.serial_number {
                write!(formatter, ":{serial}")?;
            }
        }
        Ok(())
    }
}

/// Failure to select one connected device.
#[derive(Debug)]
pub enum UsbFindError {
    /// Enumerating the bus failed.
    List(nusb::Error),
    /// No connected device satisfied the selector and the role's filter.
    NotFound {
        /// What the device was wanted for.
        role: &'static str,
        /// Selector that was applied.
        selector: UsbSelector,
        /// Every enumerated device, for the operator.
        connected: Vec<String>,
    },
}

impl fmt::Display for UsbFindError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::List(error) => write!(formatter, "USB enumeration failed: {error}"),
            Self::NotFound {
                role,
                selector,
                connected,
            } => {
                write!(
                    formatter,
                    "no USB device for the {role} matches {selector}; connected:"
                )?;
                if connected.is_empty() {
                    formatter.write_str(" none")?;
                }
                for device in connected {
                    write!(formatter, " [{device}]")?;
                }
                Ok(())
            }
        }
    }
}

impl Error for UsbFindError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::List(error) => Some(error),
            Self::NotFound { .. } => None,
        }
    }
}

/// Finds the first connected device that the selector and `accept` both
/// admit.
///
/// # Errors
///
/// Returns [`UsbFindError`] when the bus cannot be enumerated or nothing
/// matches; the latter lists every connected device.
pub fn find_device(
    selector: &UsbSelector,
    role: &'static str,
    accept: impl Fn(&DeviceInfo) -> bool,
) -> Result<DeviceInfo, UsbFindError> {
    let devices = list_devices()?;
    devices
        .iter()
        .find(|info| selector.matches(info) && accept(info))
        .cloned()
        .ok_or_else(|| UsbFindError::NotFound {
            role,
            selector: selector.clone(),
            connected: devices.iter().map(describe).collect(),
        })
}

/// Lists connected USB devices for callers that must inspect every match.
///
/// # Errors
///
/// Returns [`UsbFindError`] if USB enumeration fails.
pub fn list_devices() -> Result<Vec<DeviceInfo>, UsbFindError> {
    let devices = nusb::list_devices().wait().map_err(UsbFindError::List)?;
    Ok(devices.collect())
}

/// Describes a device by identifiers, bus location, and product string.
#[must_use]
pub fn describe(info: &DeviceInfo) -> String {
    let mut text = format!(
        "{:04x}:{:04x} bus {} address {}",
        info.vendor_id(),
        info.product_id(),
        info.bus_id(),
        info.device_address()
    );
    if let Some(product) = info.product_string() {
        text.push(' ');
        text.push_str(product);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{UsbSelector, UsbSelectorError};

    #[test]
    fn parses_every_selector_form() {
        assert_eq!(UsbSelector::parse("usb"), Ok(UsbSelector::default()));
        assert_eq!(
            UsbSelector::parse("usb:303A:4001"),
            Ok(UsbSelector {
                vendor_id: Some(0x303a),
                product_id: Some(0x4001),
                serial_number: None,
            })
        );
        assert_eq!(
            UsbSelector::parse("usb:0e8d:1887:AB:12"),
            Ok(UsbSelector {
                vendor_id: Some(0x0e8d),
                product_id: Some(0x1887),
                serial_number: Some("AB:12".to_owned()),
            })
        );
        for invalid in [
            "usb:",
            "usb:303a",
            "usb:303a:",
            "usb:zz:4001",
            "usbx",
            "/dev/usb",
        ] {
            assert_eq!(
                UsbSelector::parse(invalid),
                Err(UsbSelectorError(invalid.to_owned())),
                "{invalid}"
            );
        }
    }

    #[test]
    fn selector_detection_defaults_and_display() {
        assert!(UsbSelector::is_selector("usb"));
        assert!(UsbSelector::is_selector("usb:1:2"));
        assert!(!UsbSelector::is_selector("/dev/ttyACM0"));
        assert!(!UsbSelector::is_selector("usbmodem"));
        let defaulted = UsbSelector::default().with_default_ids(0x303a, 0x4001);
        assert_eq!(defaulted.to_string(), "usb:303a:4001");
        let explicit = UsbSelector::parse("usb:1234:abcd:S1")
            .unwrap()
            .with_default_ids(0x303a, 0x4001);
        assert_eq!(explicit.to_string(), "usb:1234:abcd:S1");
        assert_eq!(UsbSelector::default().to_string(), "usb");
    }
}
