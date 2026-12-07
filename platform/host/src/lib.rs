use std::sync::Arc;

use dvd_p4_mpeg2::{FrameAllocation, FrameLayout, FrameStore};

pub mod audio;
mod benchmark;
mod caption_text;
pub mod companion;
mod compare;
mod decode;
pub mod diagnostics;
pub mod drive;
pub mod image_drive;
mod io_retry;
pub mod kiosk_ui;
pub mod link;
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod neon;
pub mod playback;
mod presentation_clock;
mod realtime;
pub mod usb;
pub mod video;

pub use benchmark::{BenchmarkReport, BenchmarkRun, benchmark_m2v};
pub use compare::{ComparisonReport, PlaneMetrics, compare_m2v};
pub use decode::{
    DEFAULT_CHUNK_BYTES, DecodeReport, HostDecodeError, HostDecodedFrame, HostVideoEvent,
    IncrementalVideoDecoder, decode_m2v, decode_m2v_bytes, drive_m2v_bytes_events,
    drive_m2v_events, write_visible_frame,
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

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<FrameAllocation<Self::WritableFrame>, Self::Error> {
        let mut frame = Vec::new();
        frame.try_reserve_exact(layout.allocation_len())?;
        frame.resize(layout.allocation_len(), 0);
        Ok(FrameAllocation::Ready(frame))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        HostFrame(Arc::new(frame))
    }
}

mod overlay;
