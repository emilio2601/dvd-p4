#![allow(unsafe_code)]

use core::arch::asm;

#[inline(always)]
pub fn cycle_count() -> u32 {
    let count;
    // SAFETY: `rdcycle` reads the calling core's architectural cycle counter
    // and has no operands other than the output register. Omitting `nomem`
    // prevents measured memory operations from crossing this boundary.
    unsafe {
        asm!("rdcycle {count}", count = out(reg) count, options(nostack));
    }
    count
}

#[inline(always)]
pub fn elapsed_since(start: u32) -> u32 {
    cycle_count().wrapping_sub(start)
}
