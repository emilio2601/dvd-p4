#![no_std]
//! Bounded DVD menu primitives. Sources and limits: `docs/DVD_MENUS.md`.
pub mod nav;
pub mod spu;
pub mod vm;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Bounds,
    Value,
    Unsupported,
    Budget,
}
pub type Result<T> = core::result::Result<T, Error>;
fn word(bytes: &[u8], at: usize) -> Result<u16> {
    let b = bytes.get(at..at + 2).ok_or(Error::Bounds)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}
fn dword(bytes: &[u8], at: usize) -> Result<u32> {
    let b = bytes.get(at..at + 4).ok_or(Error::Bounds)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}
