//! Linux optical-drive control through the public CD-ROM ioctl ABI.
//! Linux UAPI `linux/cdrom.h`: `CDROM_DRIVE_STATUS`, `CDS_*`, `CDSL_CURRENT`,
//! `CDROMEJECT`, `CDROMCLOSETRAY`, and `CDROM_LOCKDOOR`. No driver source is used.
#![allow(unsafe_code)]
use std::{
    fs::OpenOptions,
    io,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Status {
    Empty,
    Open,
    Ready,
    NotReady,
}
fn open(path: &Path) -> io::Result<std::fs::File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
}
pub(super) fn status(path: &Path) -> io::Result<Status> {
    let file = open(path)?;
    // SAFETY: This ioctl accepts an integer slot, not a pointer. The fd is live.
    let value = unsafe { libc::ioctl(file.as_raw_fd(), 0x5326, 0x7fff_ffff as libc::c_int) };
    match value {
        -1 => Err(io::Error::last_os_error()),
        1 => Ok(Status::Empty),
        2 => Ok(Status::Open),
        4 => Ok(Status::Ready),
        _ => Ok(Status::NotReady),
    }
}
pub(super) fn tray(path: &Path, close: bool) -> io::Result<()> {
    let file = open(path)?;
    // SAFETY: These ioctls take no pointer. Only the owned child is stopped first.
    let result = unsafe {
        if !close {
            libc::ioctl(file.as_raw_fd(), 0x5329, 0);
        }
        libc::ioctl(file.as_raw_fd(), if close { 0x5319 } else { 0x5309 }, 0)
    };
    match result {
        0 => Ok(()),
        -1 => Err(io::Error::last_os_error()),
        status => Err(io::Error::other(format!(
            "tray command returned status {status:#x}; close a manual tray by hand"
        ))),
    }
}
