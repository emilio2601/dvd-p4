#![doc = "Bounded, recycling frame storage for platform decoder integrations."]

use std::{
    collections::TryReserveError,
    sync::{Arc, Mutex, MutexGuard},
};

use dvd_p4_mpeg2::{FrameAllocation, FrameLayout, FrameStore};

/// Platform policy for allocating one contiguous frame buffer.
pub trait FrameBufferFactory {
    /// Owned buffer type. Embedded implementations can use a PSRAM-backed owner.
    type Buffer: AsRef<[u8]> + AsMut<[u8]> + Send + 'static;
    /// Permanent allocation failure.
    type Error;

    /// Allocates exactly `len` initialized bytes.
    ///
    /// # Errors
    ///
    /// Returns a platform-specific error when the allocation cannot be made.
    fn try_allocate(&mut self, len: usize) -> Result<Self::Buffer, Self::Error>;
}

/// Host/default factory backed by the process allocator.
#[derive(Clone, Copy, Debug, Default)]
pub struct BoxFrameFactory;

impl FrameBufferFactory for BoxFrameFactory {
    type Buffer = Box<[u8]>;
    type Error = TryReserveError;

    fn try_allocate(&mut self, len: usize) -> Result<Self::Buffer, Self::Error> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len)?;
        bytes.resize(len, 0);
        Ok(bytes.into_boxed_slice())
    }
}

/// Current bounded-pool occupancy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FramePoolSnapshot {
    /// Maximum number of allocated frame buffers.
    pub capacity: usize,
    /// Buffers currently allocated, including recycled free buffers.
    pub allocated: usize,
    /// Allocated buffers available for immediate reuse.
    pub free: usize,
}

impl FramePoolSnapshot {
    /// Buffers currently writable or retained by shared frame handles.
    #[must_use]
    pub const fn live(self) -> usize {
        self.allocated - self.free
    }
}

#[derive(Debug)]
struct PoolState<B> {
    capacity: usize,
    allocated: usize,
    free: Vec<B>,
}

/// Bounded frame store that recycles allocations after their last shared owner.
///
/// Freezing moves the writable buffer behind an [`Arc`] without copying its
/// pixels. A buffer returns to the free list only after every cloned
/// [`PooledFrame`] has been dropped.
#[derive(Debug)]
pub struct FramePool<F: FrameBufferFactory> {
    factory: F,
    state: Arc<Mutex<PoolState<F::Buffer>>>,
}

impl<F> Clone for FramePool<F>
where
    F: FrameBufferFactory + Clone,
{
    fn clone(&self) -> Self {
        Self {
            factory: self.factory.clone(),
            state: Arc::clone(&self.state),
        }
    }
}

impl<F: FrameBufferFactory> FramePool<F> {
    /// Creates a pool with an explicit maximum number of frame allocations.
    ///
    /// # Panics
    ///
    /// Panics when `capacity` is zero.
    #[must_use]
    pub fn new(factory: F, capacity: usize) -> Self {
        assert!(capacity != 0, "frame pool capacity must be nonzero");
        Self {
            factory,
            state: Arc::new(Mutex::new(PoolState {
                capacity,
                allocated: 0,
                free: Vec::new(),
            })),
        }
    }

    /// Reports current occupancy without exposing individual buffers.
    #[must_use]
    pub fn snapshot(&self) -> FramePoolSnapshot {
        let state = lock_recovering_poison(&self.state);
        FramePoolSnapshot {
            capacity: state.capacity,
            allocated: state.allocated,
            free: state.free.len(),
        }
    }
}

impl Default for FramePool<BoxFrameFactory> {
    fn default() -> Self {
        Self::new(BoxFrameFactory, 4)
    }
}

/// Unique writable lease for one pool buffer.
#[derive(Debug)]
pub struct WritableFrame<B: AsRef<[u8]> + AsMut<[u8]>> {
    buffer: Option<B>,
    state: Arc<Mutex<PoolState<B>>>,
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> AsRef<[u8]> for WritableFrame<B> {
    fn as_ref(&self) -> &[u8] {
        self.buffer
            .as_ref()
            .expect("writable frame buffer is present")
            .as_ref()
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> AsMut<[u8]> for WritableFrame<B> {
    fn as_mut(&mut self) -> &mut [u8] {
        self.buffer
            .as_mut()
            .expect("writable frame buffer is present")
            .as_mut()
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> Drop for WritableFrame<B> {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            lock_recovering_poison(&self.state).free.push(buffer);
        }
    }
}

#[derive(Debug)]
struct FrozenFrame<B> {
    buffer: Option<B>,
    state: Arc<Mutex<PoolState<B>>>,
}

impl<B> Drop for FrozenFrame<B> {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            lock_recovering_poison(&self.state).free.push(buffer);
        }
    }
}

/// Cloneable immutable lease retaining one pool buffer.
#[derive(Debug)]
pub struct PooledFrame<B>(Arc<FrozenFrame<B>>);

impl<B> Clone for PooledFrame<B> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<B: AsRef<[u8]>> AsRef<[u8]> for PooledFrame<B> {
    fn as_ref(&self) -> &[u8] {
        self.0
            .buffer
            .as_ref()
            .expect("frozen frame buffer is present")
            .as_ref()
    }
}

impl<F> FrameStore for FramePool<F>
where
    F: FrameBufferFactory,
{
    type WritableFrame = WritableFrame<F::Buffer>;
    type SharedFrame = PooledFrame<F::Buffer>;
    type Error = F::Error;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<FrameAllocation<Self::WritableFrame>, Self::Error> {
        let len = layout.allocation_len();
        {
            let mut state = lock_recovering_poison(&self.state);
            if let Some(index) = state
                .free
                .iter()
                .position(|buffer| buffer.as_ref().len() == len)
            {
                let buffer = state.free.swap_remove(index);
                return Ok(FrameAllocation::Ready(WritableFrame {
                    buffer: Some(buffer),
                    state: Arc::clone(&self.state),
                }));
            }

            if state.allocated == state.capacity {
                if state.free.pop().is_some() {
                    state.allocated -= 1;
                } else {
                    return Ok(FrameAllocation::TemporarilyUnavailable);
                }
            }
            state.allocated += 1;
        }

        match self.factory.try_allocate(len) {
            Ok(buffer) => Ok(FrameAllocation::Ready(WritableFrame {
                buffer: Some(buffer),
                state: Arc::clone(&self.state),
            })),
            Err(error) => {
                lock_recovering_poison(&self.state).allocated -= 1;
                Err(error)
            }
        }
    }

    fn freeze(&mut self, mut frame: Self::WritableFrame) -> Self::SharedFrame {
        let buffer = frame
            .buffer
            .take()
            .expect("writable frame buffer is present");
        PooledFrame(Arc::new(FrozenFrame {
            buffer: Some(buffer),
            state: Arc::clone(&frame.state),
        }))
    }
}

fn lock_recovering_poison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use dvd_p4_mpeg2::{
        AspectRatio, DecodeLimits, FrameAllocation, FrameRate, FrameStore, IntraQuantizerMatrix,
        NonIntraQuantizerMatrix, SequenceParameters, StreamPosition,
    };

    use super::{FrameBufferFactory, FramePool};

    #[derive(Clone, Debug, Default)]
    struct TestFactory;

    impl FrameBufferFactory for TestFactory {
        type Buffer = Box<[u8]>;
        type Error = Infallible;

        fn try_allocate(&mut self, len: usize) -> Result<Self::Buffer, Self::Error> {
            Ok(vec![0; len].into_boxed_slice())
        }
    }

    fn layout(width: u16, height: u16) -> dvd_p4_mpeg2::FrameLayout {
        dvd_p4_mpeg2::FrameLayout::for_sequence(
            SequenceParameters {
                position: StreamPosition::byte(0),
                width,
                height,
                bit_rate_value: 1,
                vbv_buffer_size_value: 1,
                intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
                non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
                aspect_ratio: AspectRatio::Ratio4By3,
                progressive_sequence: true,
                frame_rate: FrameRate::Fps25,
                frame_rate_extension_n: 0,
                frame_rate_extension_d: 0,
                low_delay: false,
            },
            DecodeLimits::default(),
        )
        .expect("test layout is valid")
    }

    fn ready<B>(allocation: FrameAllocation<B>) -> B {
        match allocation {
            FrameAllocation::Ready(frame) => frame,
            FrameAllocation::TemporarilyUnavailable => panic!("expected a frame"),
        }
    }

    #[test]
    fn freeze_preserves_the_pixel_allocation() {
        let mut pool = FramePool::new(TestFactory, 1);
        let writable = ready(
            pool.try_allocate(layout(16, 16))
                .expect("allocation succeeds"),
        );
        let address = writable.as_ref().as_ptr();

        let frozen = pool.freeze(writable);

        assert_eq!(frozen.as_ref().as_ptr(), address);
        assert_eq!(pool.snapshot().live(), 1);
    }

    #[test]
    fn clones_delay_recycling_until_the_last_owner_drops() {
        let mut pool = FramePool::new(TestFactory, 1);
        let writable = ready(
            pool.try_allocate(layout(16, 16))
                .expect("allocation succeeds"),
        );
        let address = writable.as_ref().as_ptr();
        let frozen = pool.freeze(writable);
        let clone = frozen.clone();

        drop(frozen);
        assert!(matches!(
            pool.try_allocate(layout(16, 16))
                .expect("pool operation succeeds"),
            FrameAllocation::TemporarilyUnavailable
        ));

        drop(clone);
        let recycled = ready(
            pool.try_allocate(layout(16, 16))
                .expect("allocation succeeds"),
        );
        assert_eq!(recycled.as_ref().as_ptr(), address);
    }

    #[test]
    fn cloned_pool_handles_share_recycled_allocations() {
        let mut first = FramePool::new(TestFactory, 1);
        let mut second = first.clone();
        let writable = ready(
            first
                .try_allocate(layout(16, 16))
                .expect("allocation succeeds"),
        );
        let address = writable.as_ref().as_ptr();
        drop(writable);

        assert_eq!(first.snapshot(), second.snapshot());
        let recycled = ready(
            second
                .try_allocate(layout(16, 16))
                .expect("allocation succeeds"),
        );
        assert_eq!(recycled.as_ref().as_ptr(), address);
    }

    #[test]
    fn a_free_wrong_sized_slot_can_be_replaced_at_capacity() {
        let mut pool = FramePool::new(TestFactory, 1);
        let first = ready(
            pool.try_allocate(layout(16, 16))
                .expect("allocation succeeds"),
        );
        drop(first);

        let second = ready(
            pool.try_allocate(layout(32, 16))
                .expect("allocation succeeds"),
        );

        assert_eq!(second.as_ref().len(), layout(32, 16).allocation_len());
        assert_eq!(pool.snapshot().allocated, 1);
    }
}
