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

#[cfg(test)]
mod robustness {
    use super::*;
    #[test]
    fn mutated_packets_and_commands_have_bounded_failure() {
        let mut bytes = [0_u8; 2048];
        let mut seed = 71_u32;
        for _ in 0..2048 {
            for b in &mut bytes {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = seed.to_be_bytes()[0];
            }
            let _ = nav::Nav::sector(&bytes);
            let _ = nav::Highlights::parse(&bytes[..979]);
            let mut machine = vm::Machine::default();
            let command = bytes[..8].try_into().unwrap();
            let _ = machine.execute(command);
            bytes[..2].copy_from_slice(&2048_u16.to_be_bytes());
            if let Ok(unit) = spu::Unit::parse(&bytes)
                && let Ok(state) = unit.state(u64::MAX)
            {
                let mut pixels = [0; 256];
                let _ = unit.pixels(state, &mut pixels);
            }
        }
    }
}
