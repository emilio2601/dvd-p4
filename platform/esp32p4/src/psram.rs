#![allow(unsafe_code)]

use std::{error::Error, ffi::c_void, fmt, ptr::NonNull, slice};

use dvd_p4_frame_pool::FrameBufferFactory;
use esp_idf_svc::sys::heap_caps_aligned_calloc;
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
    pub(crate) fn try_allocate_aligned(
        len: usize,
        alignment: usize,
    ) -> Result<Self, PsramAllocationError> {
        // SAFETY: callers supply a Rust type alignment (a power of two).
        // ESP-IDF heap_caps_aligned_calloc returns zeroed storage with
        // that alignment. heap_caps_free accepts this allocation.
        let pointer = unsafe {
            heap_caps_aligned_calloc(alignment, 1, len, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT)
                .cast::<u8>()
        };
        NonNull::new(pointer)
            .map(|pointer| Self { pointer, len })
            .ok_or(PsramAllocationError { requested: len })
    }

    #[cfg_attr(
        not(any(feature = "usb-test", feature = "playback-proxy")),
        allow(dead_code)
    )]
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

/// One initialized platform value owned in PSRAM.
#[cfg(feature = "playback-proxy")]
pub struct PsramBox<T> {
    pointer: NonNull<T>,
}
// SAFETY: the unique allocation moves with its value and exposes only borrows.
#[cfg(feature = "playback-proxy")]
unsafe impl<T: Send> Send for PsramBox<T> {}
// SAFETY: shared access has the same requirements as shared access to T.
#[cfg(feature = "playback-proxy")]
unsafe impl<T: Sync> Sync for PsramBox<T> {}
#[cfg(feature = "playback-proxy")]
impl<T> PsramBox<T> {
    pub fn try_new(value: T) -> Result<Self, PsramAllocationError> {
        let requested = std::mem::size_of::<T>().max(1);
        // SAFETY: allocate uniquely owned, correctly aligned storage for T.
        let raw = unsafe {
            heap_caps_aligned_calloc(
                std::mem::align_of::<T>(),
                1,
                requested,
                MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT,
            )
        };
        let pointer = NonNull::new(raw.cast::<T>()).ok_or(PsramAllocationError { requested })?;
        // SAFETY: the allocation has room and alignment for this moved value.
        unsafe {
            pointer.as_ptr().write(value);
        }
        Ok(Self { pointer })
    }
    pub fn into_inner(self) -> T {
        let owner = std::mem::ManuallyDrop::new(self);
        // SAFETY: consuming the sole owner moves T out before freeing storage.
        unsafe {
            let value = owner.pointer.as_ptr().read();
            heap_caps_free(owner.pointer.as_ptr().cast());
            value
        }
    }
}
#[cfg(feature = "playback-proxy")]
impl<T> std::ops::Deref for PsramBox<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the initialized allocation is live for this shared borrow.
        unsafe { self.pointer.as_ref() }
    }
}
#[cfg(feature = "playback-proxy")]
impl<T> std::ops::DerefMut for PsramBox<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the unique owner is exclusively borrowed.
        unsafe { self.pointer.as_mut() }
    }
}
#[cfg(feature = "playback-proxy")]
impl<T> Drop for PsramBox<T> {
    fn drop(&mut self) {
        // SAFETY: drop the sole live value, then free its allocation once.
        unsafe {
            self.pointer.as_ptr().drop_in_place();
            heap_caps_free(self.pointer.as_ptr().cast());
        }
    }
}

/// Zeroed AC-3 floating-point samples held in PSRAM.
#[cfg(feature = "playback-proxy")]
pub struct PsramF32Buffer(PsramBuffer);

#[cfg(feature = "playback-proxy")]
impl PsramF32Buffer {
    pub fn try_allocate(samples: usize) -> Result<Self, PsramAllocationError> {
        let bytes =
            samples
                .checked_mul(std::mem::size_of::<f32>())
                .ok_or(PsramAllocationError {
                    requested: usize::MAX,
                })?;
        PsramBuffer::try_allocate_aligned(bytes, std::mem::align_of::<f32>()).map(Self)
    }
}

#[cfg(feature = "playback-proxy")]
impl AsMut<[f32]> for PsramF32Buffer {
    fn as_mut(&mut self) -> &mut [f32] {
        // SAFETY: the owned allocation is aligned for f32, has a multiple of
        // four initialized zero bytes, and is mutably borrowed here.
        unsafe {
            slice::from_raw_parts_mut(
                self.0.as_mut().as_mut_ptr().cast::<f32>(),
                self.0.len / std::mem::size_of::<f32>(),
            )
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PsramFrameFactory;

impl FrameBufferFactory for PsramFrameFactory {
    type Buffer = PsramBuffer;
    type Error = PsramAllocationError;

    fn try_allocate(&mut self, len: usize) -> Result<Self::Buffer, Self::Error> {
        PsramBuffer::try_allocate_aligned(len, 16)
    }
}

/// AC-3 scratch storage initialized directly in PSRAM, without a large stack copy.
#[cfg(feature = "playback-proxy")]
pub struct Ac3Workspace {
    pointer: NonNull<dvd_p4_ac3::Workspace>,
}
#[cfg(feature = "playback-proxy")]
impl Ac3Workspace {
    pub fn try_allocate() -> Result<Self, PsramAllocationError> {
        use dvd_p4_ac3::Workspace;
        use std::mem::{MaybeUninit, align_of, size_of};
        let requested = size_of::<Workspace>();
        // SAFETY: allocate uniquely owned storage of the exact workspace size.
        let raw = unsafe {
            heap_caps_aligned_calloc(
                align_of::<Workspace>(),
                1,
                requested,
                MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT,
            )
        };
        let Some(pointer) = NonNull::new(raw.cast::<MaybeUninit<Workspace>>()) else {
            return Err(PsramAllocationError { requested });
        };
        if !(raw as usize).is_multiple_of(align_of::<Workspace>()) {
            // SAFETY: allocation has not been initialized or published.
            unsafe {
                heap_caps_free(raw);
            }
            return Err(PsramAllocationError { requested });
        }
        // Workspace explicitly guarantees that all-zero bytes equal Default.
        // calloc initializes all bytes; size and alignment were checked above.
        Ok(Self {
            pointer: pointer.cast(),
        })
    }
}
#[cfg(feature = "playback-proxy")]
impl std::ops::Deref for Ac3Workspace {
    type Target = dvd_p4_ac3::Workspace;
    fn deref(&self) -> &Self::Target {
        // SAFETY: initialized, aligned allocation remains live while borrowed.
        unsafe { self.pointer.as_ref() }
    }
}
#[cfg(feature = "playback-proxy")]
impl std::ops::DerefMut for Ac3Workspace {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: this unique owner has an exclusive borrow.
        unsafe { self.pointer.as_mut() }
    }
}
#[cfg(feature = "playback-proxy")]
impl Drop for Ac3Workspace {
    fn drop(&mut self) {
        // SAFETY: the initialized workspace has one owner and no remaining borrows.
        unsafe {
            self.pointer.as_ptr().drop_in_place();
            heap_caps_free(self.pointer.as_ptr().cast());
        }
    }
}

/// A queued caption snapshot backed by PSRAM.
#[cfg(feature = "playback-proxy")]
pub struct PsramCaptionScreens(PsramBuffer);
#[cfg(feature = "playback-proxy")]
impl PsramCaptionScreens {
    pub fn try_snapshot(decoder: &dvd_p4_cea608::Decoder) -> std::io::Result<Self> {
        type Screens = [dvd_p4_cea608::Screen; 4];
        let mut storage = PsramBuffer::try_allocate_aligned(
            std::mem::size_of::<Screens>(),
            std::mem::align_of::<Screens>(),
        )
        .map_err(std::io::Error::other)?;
        if !(storage.as_ref().as_ptr() as usize).is_multiple_of(std::mem::align_of::<Screens>()) {
            return Err(std::io::Error::other("caption storage alignment"));
        }
        storage.as_mut().fill(0);
        // SAFETY: Cell contains only char, u8 and bool. All-zero bytes are
        // valid for each field. Storage size and alignment were checked, and
        // the allocation is exclusively owned. No references escape mutation.
        let screens = unsafe { &mut *storage.as_mut().as_mut_ptr().cast::<Screens>() };
        for (channel, output) in screens.iter_mut().enumerate() {
            output.copy_from_slice(
                decoder
                    .screen(channel)
                    .ok_or_else(|| std::io::Error::other("caption channel"))?,
            );
        }
        Ok(Self(storage))
    }
}
#[cfg(feature = "playback-proxy")]
impl std::ops::Deref for PsramCaptionScreens {
    type Target = [dvd_p4_cea608::Screen; 4];
    fn deref(&self) -> &Self::Target {
        // SAFETY: construction initialized all cells in aligned storage;
        // storage remains immutable and live while borrowed.
        unsafe { &*self.0.as_ref().as_ptr().cast::<Self::Target>() }
    }
}

/// Fixed-capacity typed storage in PSRAM. Only initialized elements are exposed.
#[cfg(feature = "playback-proxy")]
pub struct PsramArray<T> {
    buffer: PsramBuffer,
    len: usize,
    capacity: usize,
    element: std::marker::PhantomData<T>,
}

#[cfg(feature = "playback-proxy")]
impl<T> PsramArray<T> {
    pub fn try_allocate(capacity: usize) -> Result<Self, PsramAllocationError> {
        let requested = capacity
            .checked_mul(std::mem::size_of::<T>())
            .filter(|&size| size != 0 && size <= isize::MAX as usize)
            .ok_or(PsramAllocationError {
                requested: usize::MAX,
            })?;
        let buffer = PsramBuffer::try_allocate_aligned(requested, std::mem::align_of::<T>())?;
        if !(buffer.pointer.as_ptr() as usize).is_multiple_of(std::mem::align_of::<T>()) {
            return Err(PsramAllocationError { requested });
        }
        Ok(Self {
            buffer,
            len: 0,
            capacity,
            element: std::marker::PhantomData,
        })
    }
    pub fn push(&mut self, value: T) -> Result<(), T> {
        if self.len == self.capacity {
            return Err(value);
        }
        // SAFETY: this aligned slot is in the owned allocation and is not yet
        // initialized. The unique borrow prevents any concurrent access.
        unsafe {
            self.buffer
                .pointer
                .as_ptr()
                .cast::<T>()
                .add(self.len)
                .write(value);
        }
        self.len += 1;
        Ok(())
    }
    pub fn clear(&mut self) {
        while self.len != 0 {
            self.len -= 1;
            // SAFETY: the slot is initialized, uniquely owned, and removed from
            // the exposed slice before its destructor runs.
            unsafe {
                self.buffer
                    .pointer
                    .as_ptr()
                    .cast::<T>()
                    .add(self.len)
                    .drop_in_place();
            }
        }
    }
}
#[cfg(feature = "playback-proxy")]
impl<T> AsRef<[T]> for PsramArray<T> {
    fn as_ref(&self) -> &[T] {
        // SAFETY: allocation and alignment were checked at construction. The
        // first `len` elements are initialized and remain live for this borrow.
        unsafe { slice::from_raw_parts(self.buffer.pointer.as_ptr().cast::<T>(), self.len) }
    }
}
#[cfg(feature = "playback-proxy")]
impl<T> AsMut<[T]> for PsramArray<T> {
    fn as_mut(&mut self) -> &mut [T] {
        // SAFETY: as above; the unique owner is mutably borrowed.
        unsafe { slice::from_raw_parts_mut(self.buffer.pointer.as_ptr().cast::<T>(), self.len) }
    }
}
#[cfg(feature = "playback-proxy")]
impl<T> Drop for PsramArray<T> {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Reusable DTS coded indexes initialized directly in PSRAM.
#[cfg(feature = "playback-proxy")]
pub struct PsramDtsCoded(PsramBuffer);

#[cfg(feature = "playback-proxy")]
impl PsramDtsCoded {
    pub fn try_allocate() -> Result<Self, PsramAllocationError> {
        use dvd_p4_dts::CodedSubframe;
        use std::mem::{align_of, size_of};

        let buffer = PsramBuffer::try_allocate_aligned(
            size_of::<CodedSubframe>(),
            align_of::<CodedSubframe>(),
        )?;
        let pointer = buffer.pointer.as_ptr().cast::<CodedSubframe>();
        // calloc sets the integer arrays and scalar fields to zero. Typed
        // writes initialize the Option fields to None before the first borrow.
        // Every field then matches CodedSubframe::empty().
        unsafe {
            std::ptr::addr_of_mut!((*pointer).vq_indices).write([[None; 32]; 8]);
            std::ptr::addr_of_mut!((*pointer).lfe_scale_index).write(None);
        }
        Ok(Self(buffer))
    }
}

#[cfg(feature = "playback-proxy")]
impl std::ops::Deref for PsramDtsCoded {
    type Target = dvd_p4_dts::CodedSubframe;

    fn deref(&self) -> &Self::Target {
        // SAFETY: construction initialized every field in aligned owned storage.
        unsafe { &*self.0.pointer.as_ptr().cast::<Self::Target>() }
    }
}

#[cfg(feature = "playback-proxy")]
impl std::ops::DerefMut for PsramDtsCoded {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: the unique borrow excludes all other access to this storage.
        unsafe { &mut *self.0.pointer.as_ptr().cast::<Self::Target>() }
    }
}

/// All-zero DTS synthesis history in PSRAM.
#[cfg(feature = "playback-proxy")]
pub struct PsramDtsSynthesis(PsramBuffer);

#[cfg(feature = "playback-proxy")]
impl PsramDtsSynthesis {
    pub fn try_allocate() -> Result<Self, PsramAllocationError> {
        use dvd_p4_dts::{MAX_PRIMARY_CHANNELS, Sample, Synthesis};
        use std::mem::{align_of, size_of};

        // Synthesis::new() consists of zeroed sample arrays. The size check
        // verifies that this allocation matches those arrays.
        const EXPECTED: usize = (MAX_PRIMARY_CHANNELS * (512 + 64) + 8) * size_of::<Sample>();
        const _: () = assert!(size_of::<Synthesis>() == EXPECTED);
        let buffer =
            PsramBuffer::try_allocate_aligned(size_of::<Synthesis>(), align_of::<Synthesis>())?;
        Ok(Self(buffer))
    }
}

#[cfg(feature = "playback-proxy")]
impl std::ops::Deref for PsramDtsSynthesis {
    type Target = dvd_p4_dts::Synthesis;

    fn deref(&self) -> &Self::Target {
        // SAFETY: the checked layout contains zeroed floating-point arrays.
        unsafe { &*self.0.pointer.as_ptr().cast::<Self::Target>() }
    }
}

#[cfg(feature = "playback-proxy")]
impl std::ops::DerefMut for PsramDtsSynthesis {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: this unique mutable borrow covers aligned owned storage.
        unsafe { &mut *self.0.pointer.as_ptr().cast::<Self::Target>() }
    }
}

/// Caption command state in platform-owned PSRAM.
#[cfg(feature = "playback-proxy")]
pub struct PsramCaptionDecoder(PsramArray<dvd_p4_cea608::Decoder>);
#[cfg(feature = "playback-proxy")]
impl PsramCaptionDecoder {
    #[inline(never)]
    pub fn try_allocate() -> std::io::Result<Self> {
        let mut values = PsramArray::try_allocate(1).map_err(std::io::Error::other)?;
        // SAFETY: the allocation has one aligned, uniquely owned slot. A
        // MaybeUninit reference does not require an initialized Decoder.
        let storage = unsafe {
            &mut *values
                .buffer
                .pointer
                .as_ptr()
                .cast::<std::mem::MaybeUninit<dvd_p4_cea608::Decoder>>()
        };
        dvd_p4_cea608::Decoder::initialize(storage);
        values.len = 1;
        Ok(Self(values))
    }
}
#[cfg(feature = "playback-proxy")]
impl std::ops::Deref for PsramCaptionDecoder {
    type Target = dvd_p4_cea608::Decoder;
    fn deref(&self) -> &Self::Target {
        &self.0.as_ref()[0]
    }
}
#[cfg(feature = "playback-proxy")]
impl std::ops::DerefMut for PsramCaptionDecoder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0.as_mut()[0]
    }
}
