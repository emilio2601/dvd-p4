//! Callback state synchronization. Linux uses POSIX priority inheritance.
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(super) use linux::Shared;

#[cfg(not(target_os = "linux"))]
pub(super) struct Shared<T>(std::sync::Mutex<T>);
#[cfg(not(target_os = "linux"))]
impl<T> Shared<T> {
    #[allow(clippy::unnecessary_wraps)]
    pub fn new(value: T) -> std::io::Result<Self> {
        Ok(Self(std::sync::Mutex::new(value)))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
