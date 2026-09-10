//! `nusb` pipes for one Bulk-Only mass-storage interface.

use core::fmt;
use std::time::Duration;

use dvd_p4_mmc::{MmcCompletion, MmcRequest, MmcTransport};
use nusb::{
    Device, DeviceInfo, Endpoint, ErrorKind, Interface, MaybeFuture,
    descriptors::{ConfigurationDescriptor, TransferType},
    transfer::{Buffer, Bulk, ControlOut, ControlType, Direction, In, Out, TransferError},
};

use crate::bot::{BotExecutor, BotPipes, PipeError, TransportFault, UsbBotError};

/// `bInterfaceClass` of a mass-storage interface.
pub const MASS_STORAGE_CLASS: u8 = 0x08;
/// `bInterfaceProtocol` of Bulk-Only Transport (clause 4.2 of the BOT
/// specification).
pub const BULK_ONLY_PROTOCOL: u8 = 0x50;
/// Class-specific Bulk-Only Mass Storage Reset request (clause 3.1).
const BULK_ONLY_MASS_STORAGE_RESET: u8 = 0xff;
/// Bound on the class-specific requests issued outside a command.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Failure while locating, claiming, or opening the Bulk-Only interface.
#[derive(Debug)]
pub enum UsbBotOpenError {
    /// Opening the device or reading its descriptors failed.
    Device(nusb::Error),
    /// The device is unconfigured or its active configuration is unknown.
    Configuration(nusb::ActiveConfigurationError),
    /// No interface carries mass-storage class with Bulk-Only protocol.
    NoBulkOnlyInterface,
    /// The Bulk-Only interface lacks a bulk IN or bulk OUT endpoint.
    MissingEndpoints {
        /// `bInterfaceNumber` inspected.
        interface: u8,
    },
    /// Claiming the interface failed, typically because a driver holds it.
    Claim {
        /// `bInterfaceNumber` requested.
        interface: u8,
        /// Failure reported by the operating system.
        error: nusb::Error,
    },
    /// Opening a bulk endpoint failed.
    Endpoint {
        /// `bEndpointAddress` requested.
        address: u8,
        /// Failure reported by `nusb`.
        error: nusb::Error,
    },
}

impl fmt::Display for UsbBotOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Device(error) => write!(formatter, "USB device open failed: {error}"),
            Self::Configuration(error) => write!(formatter, "USB device {error}"),
            Self::NoBulkOnlyInterface => formatter
                .write_str("no interface with mass-storage class 08h and Bulk-Only protocol 50h"),
            Self::MissingEndpoints { interface } => write!(
                formatter,
                "interface {interface} has no bulk IN and bulk OUT endpoint pair"
            ),
            Self::Claim { interface, error } if error.kind() == ErrorKind::Busy => write!(
                formatter,
                "interface {interface} is held by a kernel driver or another process ({error}); \
                 on Linux the usb-storage driver is detached automatically, on macOS the Apple \
                 mass-storage driver cannot be detached from user space"
            ),
            Self::Claim { interface, error } => {
                write!(formatter, "claiming interface {interface} failed: {error}")
            }
            Self::Endpoint { address, error } => {
                write!(formatter, "opening endpoint {address:#04x} failed: {error}")
            }
        }
    }
}

impl std::error::Error for UsbBotOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Device(error) | Self::Claim { error, .. } | Self::Endpoint { error, .. } => {
                Some(error)
            }
            Self::Configuration(error) => Some(error),
            Self::NoBulkOnlyInterface | Self::MissingEndpoints { .. } => None,
        }
    }
}

/// Bulk-Only interface endpoints selected from the active configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BulkOnlyEndpoints {
    interface: u8,
    bulk_in: u8,
    bulk_out: u8,
}

fn find_bulk_only_interface(
    configuration: &ConfigurationDescriptor<'_>,
) -> Result<BulkOnlyEndpoints, UsbBotOpenError> {
    let interface = configuration
        .interfaces()
        .map(|group| group.first_alt_setting())
        .find(|descriptor| {
            descriptor.class() == MASS_STORAGE_CLASS && descriptor.protocol() == BULK_ONLY_PROTOCOL
        })
        .ok_or(UsbBotOpenError::NoBulkOnlyInterface)?;
    let bulk = |direction: Direction| {
        interface
            .endpoints()
            .find(|endpoint| {
                endpoint.transfer_type() == TransferType::Bulk && endpoint.direction() == direction
            })
            .map(|endpoint| endpoint.address())
    };
    match (bulk(Direction::In), bulk(Direction::Out)) {
        (Some(bulk_in), Some(bulk_out)) => Ok(BulkOnlyEndpoints {
            interface: interface.interface_number(),
            bulk_in,
            bulk_out,
        }),
        _ => Err(UsbBotOpenError::MissingEndpoints {
            interface: interface.interface_number(),
        }),
    }
}

#[derive(Debug)]
struct UsbPipes {
    _device: Device,
    interface: Interface,
    interface_number: u8,
    bulk_in: Endpoint<Bulk, In>,
    bulk_out: Endpoint<Bulk, Out>,
}

fn transfer_failure(error: TransferError) -> PipeError {
    match error {
        TransferError::Stall => PipeError::Stall,
        TransferError::Cancelled => PipeError::Timeout,
        TransferError::Disconnected => PipeError::Disconnected,
        TransferError::Fault | TransferError::InvalidArgument | TransferError::Unknown(_) => {
            PipeError::Fault(error.to_string())
        }
    }
}

fn usb_failure(error: &nusb::Error) -> PipeError {
    if error.kind() == ErrorKind::Disconnected {
        PipeError::Disconnected
    } else {
        PipeError::Fault(error.to_string())
    }
}

impl BotPipes for UsbPipes {
    fn send(&mut self, bytes: &[u8], timeout: Duration) -> Result<(), PipeError> {
        let completion = self
            .bulk_out
            .transfer_blocking(Buffer::from(bytes), timeout);
        completion.status.map_err(transfer_failure)?;
        if completion.actual_len == bytes.len() {
            Ok(())
        } else {
            Err(PipeError::Fault(format!(
                "sent {} of {} bytes",
                completion.actual_len,
                bytes.len()
            )))
        }
    }

    fn receive(&mut self, destination: &mut [u8], timeout: Duration) -> Result<usize, PipeError> {
        // An IN transfer must request a whole number of packets; the device
        // ends a shorter phase with a short packet.
        let packet = self.bulk_in.max_packet_size().max(1);
        let requested = destination.len().div_ceil(packet).max(1) * packet;
        let completion = self
            .bulk_in
            .transfer_blocking(Buffer::new(requested), timeout);
        completion.status.map_err(transfer_failure)?;
        let received = &completion.buffer[..completion.actual_len];
        if received.len() > destination.len() {
            return Err(PipeError::Fault(format!(
                "device sent {} bytes for a {}-byte phase",
                received.len(),
                destination.len()
            )));
        }
        destination[..received.len()].copy_from_slice(received);
        Ok(received.len())
    }

    fn clear_in_halt(&mut self) -> Result<(), PipeError> {
        self.bulk_in
            .clear_halt()
            .wait()
            .map_err(|error| usb_failure(&error))
    }

    fn clear_out_halt(&mut self) -> Result<(), PipeError> {
        self.bulk_out
            .clear_halt()
            .wait()
            .map_err(|error| usb_failure(&error))
    }

    fn mass_storage_reset(&mut self, timeout: Duration) -> Result<(), PipeError> {
        self.interface
            .control_out(
                ControlOut {
                    control_type: ControlType::Class,
                    recipient: nusb::transfer::Recipient::Interface,
                    request: BULK_ONLY_MASS_STORAGE_RESET,
                    value: 0,
                    index: u16::from(self.interface_number),
                    data: &[],
                },
                timeout,
            )
            .wait()
            .map_err(transfer_failure)
    }
}

/// [`MmcTransport`] over the Bulk-Only interface of one USB device.
#[derive(Debug)]
pub struct UsbBotTransport {
    executor: BotExecutor<UsbPipes>,
    description: String,
}

impl UsbBotTransport {
    /// Returns the Bulk-Only interface number advertised by an enumerated
    /// device, without opening it.
    #[must_use]
    pub fn bulk_only_interface(info: &DeviceInfo) -> Option<u8> {
        info.interfaces()
            .find(|interface| {
                interface.class() == MASS_STORAGE_CLASS
                    && interface.protocol() == BULK_ONLY_PROTOCOL
            })
            .map(nusb::InterfaceInfo::interface_number)
    }

    /// Opens the device, detaches the kernel mass-storage driver where the
    /// platform allows it, claims the Bulk-Only interface, and opens its two
    /// bulk endpoints. Commands address logical unit 0.
    ///
    /// # Errors
    ///
    /// Returns [`UsbBotOpenError`] when the device cannot be opened, carries no
    /// Bulk-Only interface, or the interface cannot be claimed.
    pub fn open(info: &DeviceInfo) -> Result<Self, UsbBotOpenError> {
        let device = info.open().wait().map_err(UsbBotOpenError::Device)?;
        let endpoints = {
            let configuration = device
                .active_configuration()
                .map_err(UsbBotOpenError::Configuration)?;
            find_bulk_only_interface(&configuration)?
        };
        let interface = device
            .detach_and_claim_interface(endpoints.interface)
            .wait()
            .map_err(|error| UsbBotOpenError::Claim {
                interface: endpoints.interface,
                error,
            })?;
        let bulk_in = interface
            .endpoint::<Bulk, In>(endpoints.bulk_in)
            .map_err(|error| UsbBotOpenError::Endpoint {
                address: endpoints.bulk_in,
                error,
            })?;
        let bulk_out = interface
            .endpoint::<Bulk, Out>(endpoints.bulk_out)
            .map_err(|error| UsbBotOpenError::Endpoint {
                address: endpoints.bulk_out,
                error,
            })?;
        let description = format!(
            "usb {:04x}:{:04x} bus {} address {} interface {} in {:#04x} out {:#04x}",
            info.vendor_id(),
            info.product_id(),
            info.bus_id(),
            info.device_address(),
            endpoints.interface,
            endpoints.bulk_in,
            endpoints.bulk_out
        );
        let pipes = UsbPipes {
            _device: device,
            interface,
            interface_number: endpoints.interface,
            bulk_in,
            bulk_out,
        };
        Ok(Self {
            executor: BotExecutor::new(pipes, 0),
            description,
        })
    }

    /// Describes the bus location and endpoints in use.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the fault behind the most recent completion whose host status
    /// is nonzero, if any.
    #[must_use]
    pub const fn last_fault(&self) -> Option<TransportFault> {
        self.executor.last_fault()
    }

    /// Issues Bulk-Only Mass Storage Reset and clears both bulk halts outside
    /// a command, for example after an aborted session.
    ///
    /// # Errors
    ///
    /// Returns the first failing pipe operation.
    pub fn reset(&mut self) -> Result<(), PipeError> {
        let pipes = self.executor.pipes_mut();
        pipes.mass_storage_reset(CONTROL_TIMEOUT)?;
        pipes.clear_in_halt()?;
        pipes.clear_out_halt()
    }
}

impl MmcTransport for UsbBotTransport {
    type Error = UsbBotError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        self.executor.execute(request, data)
    }
}

#[cfg(test)]
mod tests {
    use super::{BulkOnlyEndpoints, UsbBotOpenError, find_bulk_only_interface};
    use nusb::descriptors::ConfigurationDescriptor;

    fn configuration(interfaces: &[&[u8]]) -> Vec<u8> {
        let mut bytes = vec![9, 2, 0, 0, 0, 1, 0, 0xa0, 50];
        for interface in interfaces {
            bytes.extend_from_slice(interface);
        }
        let total = u16::try_from(bytes.len()).unwrap();
        bytes[2..4].copy_from_slice(&total.to_le_bytes());
        bytes[4] = u8::try_from(interfaces.len()).unwrap();
        bytes
    }

    fn interface(number: u8, class: u8, protocol: u8, endpoints: &[(u8, u8)]) -> Vec<u8> {
        let mut bytes = vec![
            9,
            4,
            number,
            0,
            u8::try_from(endpoints.len()).unwrap(),
            class,
            0x02,
            protocol,
            0,
        ];
        for (address, attributes) in endpoints {
            bytes.extend_from_slice(&[7, 5, *address, *attributes, 0, 2, 0]);
        }
        bytes
    }

    #[test]
    fn selects_the_bulk_only_interface_and_its_bulk_pair() {
        let bytes = configuration(&[
            &interface(0, 0x02, 0, &[(0x81, 3)]),
            &interface(1, 0x08, 0x50, &[(0x83, 3), (0x82, 2), (0x02, 2)]),
        ]);
        let descriptor = ConfigurationDescriptor::new(&bytes).unwrap();
        assert_eq!(
            find_bulk_only_interface(&descriptor).unwrap(),
            BulkOnlyEndpoints {
                interface: 1,
                bulk_in: 0x82,
                bulk_out: 0x02
            }
        );
    }

    #[test]
    fn rejects_configurations_without_a_usable_bulk_only_interface() {
        let no_class = configuration(&[&interface(0, 0x08, 0x01, &[(0x81, 2), (0x02, 2)])]);
        assert!(matches!(
            find_bulk_only_interface(&ConfigurationDescriptor::new(&no_class).unwrap()),
            Err(UsbBotOpenError::NoBulkOnlyInterface)
        ));
        let no_out = configuration(&[&interface(0, 0x08, 0x50, &[(0x81, 2)])]);
        assert!(matches!(
            find_bulk_only_interface(&ConfigurationDescriptor::new(&no_out).unwrap()),
            Err(UsbBotOpenError::MissingEndpoints { interface: 0 })
        ));
    }
}
