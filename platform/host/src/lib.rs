use dvd_p4_mpeg2::{FrameAllocator, FrameLayout};

mod benchmark;
mod compare;
mod decode;

pub use benchmark::{BenchmarkReport, BenchmarkRun, benchmark_m2v};
pub use compare::{ComparisonReport, PlaneMetrics, compare_m2v};
pub use decode::{
    DEFAULT_CHUNK_BYTES, DecodeReport, HostDecodeError, decode_m2v, decode_m2v_bytes,
    write_visible_frame,
};

/// Host allocation policy for one checked contiguous YUV420 frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostFrameAllocator;

impl FrameAllocator for HostFrameAllocator {
    type Frame = Vec<u8>;
    type Error = std::collections::TryReserveError;

    fn allocate(&mut self, layout: FrameLayout) -> Result<Self::Frame, Self::Error> {
        let mut frame = Vec::new();
        frame.try_reserve_exact(layout.allocation_len())?;
        frame.resize(layout.allocation_len(), 0);
        Ok(frame)
    }
}
