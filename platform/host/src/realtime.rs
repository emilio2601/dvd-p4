//! Linux scheduling for the device callback and short graphics submissions.
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::{PresentationGuard, promote_audio};

#[cfg(not(target_os = "linux"))]
pub(crate) struct PresentationGuard;
#[cfg(not(target_os = "linux"))]
impl PresentationGuard {
    pub fn enter() -> Self {
        Self
    }
}
#[cfg(not(target_os = "linux"))]
pub(crate) fn promote_audio() {}

#[cfg(not(target_os = "linux"))]
impl Drop for PresentationGuard {
    fn drop(&mut self) {}
}
