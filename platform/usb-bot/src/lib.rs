#![doc = "USB Mass Storage Bulk-Only Transport backend for the host companion."]
//!
//! The transport speaks the Bulk-Only Transport (BOT) protocol of the USB
//! Mass Storage Class Bulk-Only Transport specification, revision 1.0,
//! directly on the drive's bulk endpoints through `nusb`. It is a peer to
//! the Linux SG/BSG passthrough backend: the MMC command layer above it is
//! unchanged, and every command still returns a portable [`MmcCompletion`].
//!
//! [`MmcCompletion`]: dvd_p4_mmc::MmcCompletion

mod bot;
mod usb;

pub use bot::{
    BotExecutor, BotPhase, BotPipes, CBW_LEN, CSW_LEN, Csw, CswError, CswStatus, HOST_STATUS_ERROR,
    HOST_STATUS_OK, HOST_STATUS_TIMEOUT, PipeError, TransportFault, UsbBotError, decode_csw,
    encode_cbw,
};
pub use usb::{BULK_ONLY_PROTOCOL, MASS_STORAGE_CLASS, UsbBotOpenError, UsbBotTransport};
