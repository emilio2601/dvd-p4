use std::sync::Arc;

use dvd_p4_mpeg2::{FrameLayout, FrameStore};

mod benchmark;
mod compare;
mod decode;

pub use benchmark::{BenchmarkReport, BenchmarkRun, benchmark_m2v};
pub use compare::{ComparisonReport, PlaneMetrics, compare_m2v};
pub use decode::{
    DEFAULT_CHUNK_BYTES, DecodeReport, HostDecodeError, HostDecodedPicture, HostVideoEvent,
    decode_m2v, decode_m2v_bytes, drive_m2v_bytes_events, drive_m2v_events, write_visible_frame,
};

/// Immutable shared host frame retaining its pixel allocation without copying.
#[derive(Clone, Debug)]
pub struct HostFrame(Arc<Vec<u8>>);

impl AsRef<[u8]> for HostFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

/// Host storage policy for checked contiguous YUV420 frames.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostFrameStore;

impl FrameStore for HostFrameStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = HostFrame;
    type Error = std::collections::TryReserveError;

    fn allocate(&mut self, layout: FrameLayout) -> Result<Self::WritableFrame, Self::Error> {
        let mut frame = Vec::new();
        frame.try_reserve_exact(layout.allocation_len())?;
        frame.resize(layout.allocation_len(), 0);
        Ok(frame)
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        HostFrame(Arc::new(frame))
    }
}
