//! `AArch64` NEON kernels. Arithmetic follows H.262 (02/2000), Annex A and
//! clauses 7.6.4, 7.6.7.1, and 7.6.8. The scalar kernels are the oracle.
#![allow(unsafe_code)]

#[cfg(test)]
mod idct;
mod q15;
pub(crate) use q15::NeonQ15InverseDct;
mod motion;
#[cfg(test)]
pub(crate) use idct::NeonInverseDct;
pub(crate) use motion::NeonMotionCompensation;

#[cfg(test)]
mod tests;
