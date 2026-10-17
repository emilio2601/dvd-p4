//! P4 companion link transports.
//!
//! [`Link::Tty`] is the CDC ACM tty the kernel exposes (`/dev/ttyACM*` on
//! Linux, `/dev/cu.usbmodem*` on macOS). [`Link::Usb`] claims the CDC
//! interfaces through `nusb` and moves bytes on the bulk endpoints directly:
//! a deep queue of small bulk IN transfers delivers bytes to the reader at
//! the granularity of the kernel driver, writes are submitted from a pool of
//! bulk OUT buffers so frames pipeline instead of waiting one at a time, and
//! DTR is driven with the CDC `SET_CONTROL_LINE_STATE` request on the
//! communications interface so the P4's session-generation handshake is
//! unchanged.

use std::{
    ffi::OsStr,
    fmt,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use nusb::{
    Device, DeviceInfo, Endpoint, ErrorKind, Interface, MaybeFuture,
    descriptors::{ConfigurationDescriptor, TransferType},
    transfer::{
        Buffer, Bulk, Completion, ControlOut, ControlType, Direction, In, Out, Recipient,
        TransferError,
    },
};
use serial2::SerialPort;

use crate::usb::{self, UsbSelector, UsbSelectorError};

/// `idVendor` of the Espressif USB-OTG CDC device.
pub const P4_VENDOR_ID: u16 = 0x303a;
/// `idProduct` of the Espressif `TinyUSB` CDC device.
pub const P4_PRODUCT_ID: u16 = 0x4001;
const CDC_COMMUNICATIONS_CLASS: u8 = 0x02;
const CDC_ABSTRACT_CONTROL_SUBCLASS: u8 = 0x02;
const CDC_DATA_CLASS: u8 = 0x0a;
/// CDC PSTN `SET_CONTROL_LINE_STATE` (USB CDC PSTN 1.2, clause 6.3.12).
const SET_CONTROL_LINE_STATE: u8 = 0x22;
const CONTROL_LINE_DTR: u16 = 0x0001;
const CONTROL_LINE_RTS: u16 = 0x0002;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(1);
/// How long DTR stays low at open before the session generation starts.
const DTR_RESET_HOLD: Duration = Duration::from_millis(500);
const TTY_BAUD_RATE: u32 = 115_200;
/// Bulk IN transfers kept queued on the data endpoint.
const IN_QUEUE_DEPTH: usize = 64;
/// Bytes requested by each bulk IN transfer; rounded up to whole packets.
///
/// A transfer completes only on a short packet or when it fills. Larger
/// transfers delayed the stream in raw DVD playback checks.
const IN_TRANSFER_BYTES: usize = 2 * 1024;
/// Bulk OUT transfers that may be in flight before a write blocks.
const OUT_QUEUE_DEPTH: usize = 16;
/// Capacity of each pooled bulk OUT buffer; longer writes are split.
const OUT_TRANSFER_BYTES: usize = 64 * 1024;

/// How to reach the P4 link, as given on the command line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinkSpec {
    /// A CDC ACM tty path.
    Tty(PathBuf),
    /// A USB selector; unspecified identifiers default to the P4's.
    Usb(UsbSelector),
}

impl LinkSpec {
    /// Interprets `usb`, `usb:VVVV:PPPP[:SERIAL]` as a USB selector and any
    /// other argument as a tty path.
    ///
    /// # Errors
    ///
    /// Returns the selector error for a malformed `usb:` argument.
    pub fn parse(argument: &OsStr) -> Result<Self, UsbSelectorError> {
        match argument.to_str() {
            Some(text) if UsbSelector::is_selector(text) => UsbSelector::parse(text)
                .map(|selector| Self::Usb(selector.with_default_ids(P4_VENDOR_ID, P4_PRODUCT_ID))),
            _ => Ok(Self::Tty(PathBuf::from(argument))),
        }
    }
}

impl fmt::Display for LinkSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tty(path) => write!(formatter, "{}", path.display()),
            Self::Usb(selector) => write!(formatter, "{selector}"),
        }
    }
}

/// One open link, shared by the sole reader and sole writer.
#[derive(Debug)]
pub enum Link {
    /// Kernel CDC ACM tty.
    Tty(TtyLink),
    /// Raw CDC bulk endpoints.
    Usb(Box<UsbCdcLink>),
}

impl Link {
    /// Opens the link and asserts DTR, starting a P4 session generation.
    ///
    /// # Errors
    ///
    /// Returns the tty or USB failure. A USB interface held by a kernel
    /// driver that cannot be detached reports `ResourceBusy`.
    pub fn open(
        spec: &LinkSpec,
        read_timeout: Duration,
        write_timeout: Duration,
    ) -> io::Result<Self> {
        match spec {
            LinkSpec::Tty(path) => TtyLink::open(path, read_timeout, write_timeout).map(Self::Tty),
            LinkSpec::Usb(selector) => UsbCdcLink::open(selector, read_timeout, write_timeout)
                .map(|link| Self::Usb(Box::new(link))),
        }
    }

    /// Describes the transport in use.
    #[must_use]
    pub fn description(&self) -> String {
        match self {
            Self::Tty(tty) => format!("tty {}", tty.path.display()),
            Self::Usb(usb) => usb.description.clone(),
        }
    }

    /// Reads with a per-call USB wait limit. Tty keeps its configured timeout.
    /// # Errors
    /// Returns a transport error.
    pub fn read_with_usb_timeout(
        &self,
        destination: &mut [u8],
        timeout: Duration,
    ) -> io::Result<usize> {
        match self {
            Self::Tty(tty) => tty.port.read(destination),
            Self::Usb(usb) => usb
                .inbound
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .read(destination, timeout),
        }
    }

    /// Sets the DTR control line.
    ///
    /// # Errors
    ///
    /// Returns the tty ioctl or USB control-transfer failure.
    pub fn set_dtr(&self, asserted: bool) -> io::Result<()> {
        match self {
            Self::Tty(tty) => tty.port.set_dtr(asserted),
            Self::Usb(usb) => usb.set_control_lines(asserted),
        }
    }
}

impl Read for &Link {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        match *self {
            Link::Tty(tty) => tty.port.read(destination),
            Link::Usb(usb) => usb.read(destination),
        }
    }
}

impl Write for &Link {
    fn write(&mut self, source: &[u8]) -> io::Result<usize> {
        match *self {
            Link::Tty(tty) => tty.port.write(source),
            Link::Usb(usb) => usb.write(source),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match *self {
            Link::Tty(tty) => tty.port.flush(),
            Link::Usb(usb) => usb.flush(),
        }
    }
}

impl Read for Link {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        (&*self).read(destination)
    }
}

impl Write for Link {
    fn write(&mut self, source: &[u8]) -> io::Result<usize> {
        (&*self).write(source)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

/// CDC ACM tty opened through the kernel driver.
#[derive(Debug)]
pub struct TtyLink {
    port: SerialPort,
    path: PathBuf,
}

impl TtyLink {
    fn open(path: &Path, read_timeout: Duration, write_timeout: Duration) -> io::Result<Self> {
        let mut port = SerialPort::open(path, TTY_BAUD_RATE)?;
        port.set_read_timeout(read_timeout)?;
        port.set_write_timeout(write_timeout)?;
        port.discard_buffers()?;
        port.set_dtr(true)?;
        Ok(Self {
            port,
            path: path.to_path_buf(),
        })
    }
}

impl Drop for TtyLink {
    fn drop(&mut self) {
        let _ = self.port.set_dtr(false);
    }
}

/// CDC interface numbers and data endpoints selected from the active
/// configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CdcEndpoints {
    control: u8,
    data: u8,
    bulk_in: u8,
    bulk_out: u8,
}

fn find_cdc_endpoints(configuration: &ConfigurationDescriptor<'_>) -> io::Result<CdcEndpoints> {
    let mut control = None;
    let mut data = None;
    for interface in configuration.interfaces() {
        let descriptor = interface.first_alt_setting();
        if control.is_none()
            && descriptor.class() == CDC_COMMUNICATIONS_CLASS
            && descriptor.subclass() == CDC_ABSTRACT_CONTROL_SUBCLASS
        {
            control = Some(descriptor.interface_number());
        }
        if data.is_none() && descriptor.class() == CDC_DATA_CLASS {
            let bulk = |direction: Direction| {
                descriptor
                    .endpoints()
                    .find(|endpoint| {
                        endpoint.transfer_type() == TransferType::Bulk
                            && endpoint.direction() == direction
                    })
                    .map(|endpoint| endpoint.address())
            };
            if let (Some(bulk_in), Some(bulk_out)) = (bulk(Direction::In), bulk(Direction::Out)) {
                data = Some((descriptor.interface_number(), bulk_in, bulk_out));
            }
        }
    }
    match (control, data) {
        (Some(control), Some((data, bulk_in, bulk_out))) => Ok(CdcEndpoints {
            control,
            data,
            bulk_in,
            bulk_out,
        }),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "device has no CDC ACM communications interface and bulk data interface pair",
        )),
    }
}

fn claim(device: &Device, interface: u8) -> io::Result<Interface> {
    device
        .detach_and_claim_interface(interface)
        .wait()
        .map_err(|error| {
            if error.kind() == ErrorKind::Busy {
                io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    format!(
                        "USB interface {interface} is held by a kernel driver or another process \
                         ({error}); Linux detaches cdc_acm automatically, macOS binds its CDC \
                         driver to class interfaces and user space cannot detach it, so use the \
                         /dev/cu.usbmodem* tty as the link there"
                    ),
                )
            } else {
                io::Error::other(format!(
                    "claiming USB interface {interface} failed: {error}"
                ))
            }
        })
}

/// Bulk IN queue and the partially consumed completion, if any.
#[derive(Debug)]
struct Inbound {
    endpoint: Endpoint<Bulk, In>,
    pending: Option<(Buffer, usize)>,
}

impl Inbound {
    fn read(&mut self, destination: &mut [u8], timeout: Duration) -> io::Result<usize> {
        loop {
            if let Some((buffer, offset)) = self.pending.as_mut() {
                let available = &buffer[*offset..];
                let count = available.len().min(destination.len());
                destination[..count].copy_from_slice(&available[..count]);
                *offset += count;
                if *offset >= buffer.len() {
                    let (buffer, _) = self.pending.take().expect("checked above");
                    self.endpoint.submit(buffer);
                }
                return Ok(count);
            }
            let completion = self
                .endpoint
                .wait_next_complete(timeout)
                .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))?;
            match completion.status {
                // A zero-length packet ends a packet-aligned burst; it carries
                // no bytes, and `Ok(0)` would read as end of stream.
                Ok(()) if completion.buffer.is_empty() => self.endpoint.submit(completion.buffer),
                Ok(()) => self.pending = Some((completion.buffer, 0)),
                Err(TransferError::Cancelled) => self.endpoint.submit(completion.buffer),
                Err(error) => return Err(io::Error::from(error)),
            }
        }
    }
}

/// Bulk OUT pool: buffers not in flight. In-flight ones are owned by the
/// endpoint until reclaimed.
#[derive(Debug)]
struct Outbound {
    endpoint: Endpoint<Bulk, Out>,
    idle: Vec<Buffer>,
}

impl Outbound {
    fn write(&mut self, source: &[u8], timeout: Duration) -> io::Result<usize> {
        self.reclaim_completed()?;
        if self.idle.is_empty() {
            self.reclaim(timeout)?;
        }
        let mut buffer = self.idle.pop().expect("reclaim refilled the pool");
        let count = source.len().min(buffer.capacity());
        buffer.clear();
        buffer.extend_from_slice(&source[..count]);
        self.endpoint.submit(buffer);
        Ok(count)
    }

    /// Returns every finished transfer to the pool without blocking.
    fn reclaim_completed(&mut self) -> io::Result<()> {
        while self.endpoint.pending() > 0 {
            match self.endpoint.wait_next_complete(Duration::ZERO) {
                Some(completion) => self.recycle(completion)?,
                None => return Ok(()),
            }
        }
        Ok(())
    }

    /// Blocks for the oldest in-flight transfer.
    fn reclaim(&mut self, timeout: Duration) -> io::Result<()> {
        let completion = self
            .endpoint
            .wait_next_complete(timeout)
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))?;
        self.recycle(completion)
    }

    /// Waits until nothing is in flight, spending at most `timeout` overall.
    fn drain(&mut self, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        while self.endpoint.pending() > 0 {
            self.reclaim(deadline.saturating_duration_since(Instant::now()))?;
        }
        Ok(())
    }

    fn recycle(&mut self, completion: Completion) -> io::Result<()> {
        let expected = completion.buffer.len();
        let actual = completion.actual_len;
        self.idle.push(completion.buffer);
        match completion.status {
            Ok(()) if actual == expected => Ok(()),
            Ok(()) => Err(io::Error::other(format!(
                "short USB OUT transfer: {actual} of {expected} bytes"
            ))),
            Err(TransferError::Cancelled) => Err(io::Error::from(io::ErrorKind::TimedOut)),
            Err(error) => Err(io::Error::from(error)),
        }
    }
}

/// CDC link on the raw USB interfaces.
///
/// Fields drop in declaration order: the data endpoints and interface are
/// released before the communications interface so that, on Linux, the
/// kernel re-attaches `cdc_acm` (which probes the communications interface
/// and needs the data interface free) and the tty comes back.
#[derive(Debug)]
pub struct UsbCdcLink {
    inbound: Mutex<Inbound>,
    outbound: Mutex<Outbound>,
    _data: Interface,
    control: Interface,
    control_interface: u8,
    _device: Device,
    read_timeout: Duration,
    write_timeout: Duration,
    description: String,
}

impl UsbCdcLink {
    /// Selects the first device matching `selector` (defaulting to the P4's
    /// identifiers) and opens it.
    ///
    /// # Errors
    ///
    /// Returns the enumeration, claim, or endpoint failure.
    pub fn open(
        selector: &UsbSelector,
        read_timeout: Duration,
        write_timeout: Duration,
    ) -> io::Result<Self> {
        let selector = selector
            .clone()
            .with_default_ids(P4_VENDOR_ID, P4_PRODUCT_ID);
        let info = usb::find_device(&selector, "P4 link", |_| true).map_err(io::Error::other)?;
        Self::open_device(&info, read_timeout, write_timeout)
    }

    /// Claims the CDC communications and data interfaces of `info`, queues
    /// the bulk IN transfers, and pulses DTR low then high.
    ///
    /// # Errors
    ///
    /// Returns the open, claim, or endpoint failure.
    pub fn open_device(
        info: &DeviceInfo,
        read_timeout: Duration,
        write_timeout: Duration,
    ) -> io::Result<Self> {
        let device = info.open().wait()?;
        let endpoints = {
            let configuration = device.active_configuration()?;
            find_cdc_endpoints(&configuration)?
        };
        let control = claim(&device, endpoints.control)?;
        let data = claim(&device, endpoints.data)?;
        let mut bulk_in = data.endpoint::<Bulk, In>(endpoints.bulk_in)?;
        let bulk_out = data.endpoint::<Bulk, Out>(endpoints.bulk_out)?;
        let packet = bulk_in.max_packet_size().max(1);
        let transfer_len = IN_TRANSFER_BYTES.div_ceil(packet) * packet;
        for _ in 0..IN_QUEUE_DEPTH {
            let buffer = bulk_in.allocate(transfer_len);
            bulk_in.submit(buffer);
        }
        let idle = (0..OUT_QUEUE_DEPTH)
            .map(|_| Buffer::new(OUT_TRANSFER_BYTES))
            .collect();
        let description = format!(
            "usb {} interfaces {}+{} in {:#04x} out {:#04x} packet {packet} \
             queue in {IN_QUEUE_DEPTH}x{transfer_len} out {OUT_QUEUE_DEPTH}x{OUT_TRANSFER_BYTES}",
            usb::describe(info),
            endpoints.control,
            endpoints.data,
            endpoints.bulk_in,
            endpoints.bulk_out
        );
        let link = Self {
            inbound: Mutex::new(Inbound {
                endpoint: bulk_in,
                pending: None,
            }),
            outbound: Mutex::new(Outbound {
                endpoint: bulk_out,
                idle,
            }),
            _data: data,
            control,
            control_interface: endpoints.control,
            _device: device,
            read_timeout,
            write_timeout,
            description,
        };
        // A previous holder killed by a signal never lowered DTR, and the P4
        // starts a session generation only on a falling edge that its stalled
        // write loop, polling DTR once per 100 ms slice, gets to see.
        link.set_control_lines(false)?;
        thread::sleep(DTR_RESET_HOLD);
        link.set_control_lines(true)?;
        Ok(link)
    }

    fn set_control_lines(&self, asserted: bool) -> io::Result<()> {
        let value = if asserted {
            CONTROL_LINE_DTR | CONTROL_LINE_RTS
        } else {
            0
        };
        self.control
            .control_out(
                ControlOut {
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request: SET_CONTROL_LINE_STATE,
                    value,
                    index: u16::from(self.control_interface),
                    data: &[],
                },
                CONTROL_TIMEOUT,
            )
            .wait()
            .map_err(io::Error::from)
    }

    fn read(&self, destination: &mut [u8]) -> io::Result<usize> {
        self.inbound
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read(destination, self.read_timeout)
    }

    fn write(&self, source: &[u8]) -> io::Result<usize> {
        self.outbound
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(source, self.write_timeout)
    }

    /// Reports failures of transfers that have finished. It does not wait for
    /// the in-flight ones: the link writer flushes after every frame, and
    /// waiting here would serialize the OUT endpoint again.
    fn flush(&self) -> io::Result<()> {
        self.outbound
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reclaim_completed()
    }
}

impl Drop for UsbCdcLink {
    /// Lets the in-flight frames reach the P4 before DTR drops and the
    /// endpoint cancels them.
    fn drop(&mut self) {
        let _ = self
            .outbound
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(self.write_timeout);
        let _ = self.set_control_lines(false);
    }
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsStr, path::PathBuf};

    use super::{CdcEndpoints, LinkSpec, find_cdc_endpoints};
    use crate::usb::UsbSelector;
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

    fn interface(number: u8, class: u8, subclass: u8, endpoints: &[(u8, u8)]) -> Vec<u8> {
        let mut bytes = vec![
            9,
            4,
            number,
            0,
            u8::try_from(endpoints.len()).unwrap(),
            class,
            subclass,
            0,
            0,
        ];
        for (address, attributes) in endpoints {
            bytes.extend_from_slice(&[7, 5, *address, *attributes, 0, 2, 0]);
        }
        bytes
    }

    #[test]
    fn link_spec_parses_usb_selectors_and_paths() {
        assert_eq!(
            LinkSpec::parse(OsStr::new("usb")),
            Ok(LinkSpec::Usb(UsbSelector {
                vendor_id: Some(0x303a),
                product_id: Some(0x4001),
                serial_number: None,
            }))
        );
        assert_eq!(
            LinkSpec::parse(OsStr::new("usb:1234:5678")),
            Ok(LinkSpec::Usb(UsbSelector {
                vendor_id: Some(0x1234),
                product_id: Some(0x5678),
                serial_number: None,
            }))
        );
        assert_eq!(
            LinkSpec::parse(OsStr::new("/dev/ttyACM1")),
            Ok(LinkSpec::Tty(PathBuf::from("/dev/ttyACM1")))
        );
        assert!(LinkSpec::parse(OsStr::new("usb:nope")).is_err());
    }

    #[test]
    fn cdc_endpoints_come_from_the_acm_control_and_data_interfaces() {
        let bytes = configuration(&[
            &interface(0, 0x02, 0x02, &[(0x81, 3)]),
            &interface(1, 0x0a, 0x00, &[(0x02, 2), (0x82, 2)]),
        ]);
        let descriptor = ConfigurationDescriptor::new(&bytes).unwrap();
        assert_eq!(
            find_cdc_endpoints(&descriptor).unwrap(),
            CdcEndpoints {
                control: 0,
                data: 1,
                bulk_in: 0x82,
                bulk_out: 0x02,
            }
        );

        let vendor_only = configuration(&[&interface(0, 0xff, 0, &[(0x81, 2), (0x01, 2)])]);
        let descriptor = ConfigurationDescriptor::new(&vendor_only).unwrap();
        assert_eq!(
            find_cdc_endpoints(&descriptor).unwrap_err().kind(),
            std::io::ErrorKind::Unsupported
        );
    }
}
