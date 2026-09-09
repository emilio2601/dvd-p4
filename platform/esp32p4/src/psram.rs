#![allow(unsafe_code)]

use std::{error::Error, ffi::c_void, fmt, ptr::NonNull, slice};

use dvd_p4_frame_pool::FrameBufferFactory;
use esp_idf_svc::sys::{MALLOC_CAP_8BIT, MALLOC_CAP_SPIRAM, heap_caps_calloc, heap_caps_free};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PsramAllocationError {
    pub requested: usize,
}

impl fmt::Display for PsramAllocationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "could not allocate {} bytes from 8-bit PSRAM",
            self.requested
        )
    }
}

impl Error for PsramAllocationError {}

#[derive(Debug)]
pub struct PsramBuffer {
    pointer: NonNull<u8>,
    len: usize,
}

// SAFETY: `PsramBuffer` uniquely owns its allocation. Moving the owner between
// tasks does not invalidate the allocation or create aliasing.
unsafe impl Send for PsramBuffer {}

// SAFETY: shared access is exposed only as an immutable `&[u8]` over a stable
// allocation, so concurrent reads from multiple tasks cannot race; mutation
// requires `&mut`, which the borrow checker keeps unique. This lets a frozen
// frame buffer travel through an `Arc` to the transmit task.
unsafe impl Sync for PsramBuffer {}

impl PsramBuffer {
    pub fn try_allocate(len: usize) -> Result<Self, PsramAllocationError> {
        // SAFETY: the capability allocator returns either null or an allocation
        // of `len` initialized bytes suitable for byte access.
        let pointer =
            unsafe { heap_caps_calloc(1, len, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT).cast::<u8>() };
        NonNull::new(pointer)
            .map(|pointer| Self { pointer, len })
            .ok_or(PsramAllocationError { requested: len })
    }
}

impl AsRef<[u8]> for PsramBuffer {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: `pointer` addresses `len` initialized bytes until `Drop`, and
        // this shared borrow cannot outlive `self`.
        unsafe { slice::from_raw_parts(self.pointer.as_ptr(), self.len) }
    }
}

impl AsMut<[u8]> for PsramBuffer {
    fn as_mut(&mut self) -> &mut [u8] {
        // SAFETY: the unique owner is mutably borrowed, so no mutable alias is
        // created for the allocation's `len` bytes.
        unsafe { slice::from_raw_parts_mut(self.pointer.as_ptr(), self.len) }
    }
}

impl Drop for PsramBuffer {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `heap_caps_calloc`, has not been freed,
        // and ownership reaches this destructor exactly once.
        unsafe { heap_caps_free(self.pointer.as_ptr().cast::<c_void>()) }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PsramFrameFactory;

impl FrameBufferFactory for PsramFrameFactory {
    type Buffer = PsramBuffer;
    type Error = PsramAllocationError;

    fn try_allocate(&mut self, len: usize) -> Result<Self::Buffer, Self::Error> {
        PsramBuffer::try_allocate(len)
    }
}
