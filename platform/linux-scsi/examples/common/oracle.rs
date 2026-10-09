//! Optional binary oracle. Only the public dvdcss API is called.
//! API: <https://videolan.videolan.me/libdvdcss/dvdcss_8h.html> (2026-10-08).
#![allow(unsafe_code)]
use std::{
    ffi::{CString, OsStr},
    io,
    os::unix::ffi::OsStrExt,
};

type Seek = unsafe extern "C" fn(*mut libc::c_void, libc::c_int, libc::c_int) -> libc::c_int;
type Read = unsafe extern "C" fn(
    *mut libc::c_void,
    *mut libc::c_void,
    libc::c_int,
    libc::c_int,
) -> libc::c_int;
type Close = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
pub struct Oracle {
    library: *mut libc::c_void,
    disc: *mut libc::c_void,
    seek: Seek,
    read: Read,
    close: Close,
}
impl Oracle {
    pub fn open(library: &OsStr, device: &OsStr) -> io::Result<Self> {
        let library = CString::new(library.as_bytes())?;
        let device = CString::new(device.as_bytes())?;
        // SAFETY: NUL-terminated paths and the documented C ABI. The caller
        // selects a trusted, prebuilt oracle library. No source is inspected.
        unsafe {
            let handle = libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if handle.is_null() {
                return Err(io::Error::other("cannot load oracle library"));
            }
            let load = |name: &std::ffi::CStr| libc::dlsym(handle, name.as_ptr());
            let open = load(c"dvdcss_open");
            let seek = load(c"dvdcss_seek");
            let read = load(c"dvdcss_read");
            let close = load(c"dvdcss_close");
            if [open, seek, read, close].iter().any(|p| p.is_null()) {
                libc::dlclose(handle);
                return Err(io::Error::other("oracle API is incomplete"));
            }
            let open = std::mem::transmute::<
                *mut libc::c_void,
                unsafe extern "C" fn(*const libc::c_char) -> *mut libc::c_void,
            >(open);
            let disc = open(device.as_ptr());
            if disc.is_null() {
                libc::dlclose(handle);
                return Err(io::Error::other("oracle cannot open disc"));
            }
            Ok(Self {
                library: handle,
                disc,
                seek: std::mem::transmute::<*mut libc::c_void, Seek>(seek),
                read: std::mem::transmute::<*mut libc::c_void, Read>(read),
                close: std::mem::transmute::<*mut libc::c_void, Close>(close),
            })
        }
    }
    pub fn compare(&self, first: u64, data: &[u8]) -> io::Result<()> {
        let first = libc::c_int::try_from(first).map_err(io::Error::other)?;
        let blocks = libc::c_int::try_from(data.len() / 2048).map_err(io::Error::other)?;
        let mut expected = vec![0; data.len()];
        // SAFETY: The handle stays live; the buffer has blocks*2048 bytes.
        // SEEK_KEY=2 and READ_DECRYPT=1 are documented public flags.
        unsafe {
            if (self.seek)(self.disc, first, 2) != first
                || (self.read)(self.disc, expected.as_mut_ptr().cast(), blocks, 1) != blocks
            {
                return Err(io::Error::other("oracle seek/read failed"));
            }
        }
        if data != expected {
            return Err(io::Error::other(
                "decrypted sectors differ from binary oracle",
            ));
        }
        Ok(())
    }
}
impl Drop for Oracle {
    fn drop(&mut self) {
        // SAFETY: Close the live instance before unloading its functions.
        unsafe {
            (self.close)(self.disc);
            libc::dlclose(self.library);
        }
    }
}
