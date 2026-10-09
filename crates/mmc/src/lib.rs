#![no_std]
#![doc = "Portable MMC commands, transport contracts, and DVD block access."]

#[cfg(test)]
extern crate std;

mod block;
mod command;
pub mod css;
pub mod wire;

pub use block::{CssState, DvdMmcDevice, MmcCommandFailure, MmcDeviceError};
pub use command::{
    Cdb, CdbError, DataDirection, InquiryData, MmcCompletion, MmcRequest, MmcTransport,
    ReadCapacity, SenseData, commands,
};

/// Largest command descriptor block accepted by the portable MMC request.
pub const MAX_CDB_LEN: usize = 16;
/// Maximum fixed-format sense data retained by the portable transport result.
pub const MAX_SENSE_LEN: usize = 252;
