#![no_main]

#[path = "../../crates/mpeg2/tests/support/frame_hash.rs"]
mod frame_hash;
mod support;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use dvd_p4_mpeg2::{
    CodedFrameSyntax, DecodeLimits, DecodeStatus, FinishProgress, FrameAllocation, FrameLayout,
    FrameStore, Mpeg2Decoder, PresentationInfo, StreamEndReason, StreamPosition, VideoEvent,
    VideoFormat,
};
use frame_hash::hash_visible_frame;
use libfuzzer_sys::fuzz_target;

use support::{ChunkPlan, chunks, plans};

#[derive(Debug, Default)]
struct StoreStats {
    allocations: AtomicUsize,
    freezes: AtomicUsize,
    live: AtomicUsize,
    peak_live: AtomicUsize,
}

impl StoreStats {
    fn acquire(&self) {
        let live = self.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_live.fetch_max(live, Ordering::SeqCst);
    }

    fn release(&self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
    }

    fn observation(&self) -> StoreObservation {
        StoreObservation {
            allocations: self.allocations.load(Ordering::SeqCst),
            freezes: self.freezes.load(Ordering::SeqCst),
            peak_live: self.peak_live.load(Ordering::SeqCst),
            live_after_decode: self.live.load(Ordering::SeqCst),
        }
    }
}

struct WritableFrame {
    pixels: Option<Vec<u8>>,
    stats: Arc<StoreStats>,
    live: bool,
}

impl AsMut<[u8]> for WritableFrame {
    fn as_mut(&mut self) -> &mut [u8] {
        self.pixels
            .as_mut()
            .expect("writable pixels exist before freeze")
    }
}

impl Drop for WritableFrame {
    fn drop(&mut self) {
        if self.live {
            self.stats.release();
        }
    }
}

struct FrozenFrame {
    pixels: Vec<u8>,
    stats: Arc<StoreStats>,
}

impl Drop for FrozenFrame {
    fn drop(&mut self) {
        self.stats.release();
    }
}

#[derive(Clone)]
struct SharedFrame(Arc<FrozenFrame>);

impl AsRef<[u8]> for SharedFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.pixels.as_slice()
    }
}

#[derive(Clone, Copy, Debug)]
struct AllocationError;

#[derive(Clone, Debug)]
struct InstrumentedFrameStore {
    stats: Arc<StoreStats>,
    fail_at: Option<usize>,
}

impl FrameStore for InstrumentedFrameStore {
    type WritableFrame = WritableFrame;
    type SharedFrame = SharedFrame;
    type Error = AllocationError;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<FrameAllocation<Self::WritableFrame>, Self::Error> {
        let allocation = self.stats.allocations.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_at == Some(allocation) {
            return Err(AllocationError);
        }
        self.stats.acquire();
        Ok(FrameAllocation::Ready(WritableFrame {
            pixels: Some(vec![0; layout.allocation_len()]),
            stats: self.stats.clone(),
            live: true,
        }))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        self.stats.freezes.fetch_add(1, Ordering::SeqCst);
        let mut frame = frame;
        let pixels = frame
            .pixels
            .take()
            .expect("freeze consumes writable pixels once");
        frame.live = false;
        SharedFrame(Arc::new(FrozenFrame {
            pixels,
            stats: self.stats.clone(),
        }))
    }
}

#[derive(Debug, Eq, PartialEq)]
enum EventObservation {
    FormatChanged(VideoFormat),
    Frame {
        syntax: CodedFrameSyntax,
        layout: FrameLayout,
        slice_count: u32,
        presentation: PresentationInfo,
        visible_sha256: [u8; 32],
    },
    StreamEnded {
        position: StreamPosition,
        reason: StreamEndReason,
    },
}

#[derive(Debug, Eq, PartialEq)]
struct Observation {
    events: Vec<EventObservation>,
    result: Result<(), String>,
    store: StoreObservation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StoreObservation {
    allocations: usize,
    freezes: usize,
    peak_live: usize,
    live_after_decode: usize,
}

fuzz_target!(|input: &[u8]| {
    let bytes = &input[..input.len().min(128 * 1_024)];
    let expected = observe(bytes, ChunkPlan::Whole, None);
    for plan in plans(bytes).into_iter().skip(1) {
        assert_eq!(observe(bytes, plan, None), expected, "chunk plan {plan:?}");
    }

    // Exercise a deterministic allocation failure without multiplying every
    // input by all possible failure indices. The same selected attempt must
    // produce identical events, errors, and live-slot cleanup under every
    // partition plan.
    let fail_at = Some(usize::from(
        bytes.first().copied().unwrap_or_default() % 4 + 1,
    ));
    let failed = observe(bytes, ChunkPlan::Whole, fail_at);
    for plan in plans(bytes).into_iter().skip(1) {
        assert_eq!(
            observe(bytes, plan, fail_at),
            failed,
            "allocation failure {fail_at:?}, chunk plan {plan:?}"
        );
    }
});

fn observe(bytes: &[u8], plan: ChunkPlan, fail_at: Option<usize>) -> Observation {
    let limits = DecodeLimits {
        max_unit_bytes: 64 * 1_024,
        ..DecodeLimits::default()
    };
    let stats = Arc::new(StoreStats::default());
    let mut decoder = Mpeg2Decoder::new(
        limits,
        InstrumentedFrameStore {
            stats: stats.clone(),
            fail_at,
        },
    );
    let mut events = Vec::new();
    let result = 'decode: {
        for chunk in chunks(bytes, plan) {
            let mut remaining = chunk;
            loop {
                let progress = match decoder.step(remaining) {
                    Ok(progress) => progress,
                    Err(error) => break 'decode Err(format!("{error:?}")),
                };
                let consumed = progress.consumed;
                remaining = &remaining[consumed..];
                match progress.status {
                    DecodeStatus::Event(event) => events.push(observe_event(event)),
                    DecodeStatus::NeedFrame(layout) => {
                        panic!("non-blocking test store unexpectedly withheld {layout:?}")
                    }
                    DecodeStatus::NeedInput if remaining.is_empty() => break,
                    DecodeStatus::NeedInput => {
                        assert_ne!(consumed, 0, "decoder made no progress with pending input")
                    }
                }
            }
        }

        loop {
            match decoder.finish_step() {
                Ok(FinishProgress::Event(event)) => events.push(observe_event(event)),
                Ok(FinishProgress::NeedFrame(layout)) => {
                    panic!("non-blocking test store unexpectedly withheld {layout:?}")
                }
                Ok(FinishProgress::Finished) => break 'decode Ok(()),
                Err(error) => break 'decode Err(format!("{error:?}")),
            }
        }
    };
    drop(decoder);
    let observation = Observation {
        events,
        result,
        store: stats.observation(),
    };
    assert_store_invariants(&observation);
    observation
}

fn observe_event(event: VideoEvent<SharedFrame>) -> EventObservation {
    match event {
        VideoEvent::FormatChanged(format) => EventObservation::FormatChanged(format),
        VideoEvent::Frame(picture) => EventObservation::Frame {
            syntax: picture.syntax,
            layout: picture.layout,
            slice_count: picture.syntax.slice_count(),
            presentation: picture.presentation,
            visible_sha256: hash_visible_frame(picture.layout, picture.frame.as_ref())
                .expect("decoder frame matches its checked layout")
                .sha256,
        },
        VideoEvent::StreamEnded { position, reason } => {
            EventObservation::StreamEnded { position, reason }
        }
    }
}

fn assert_store_invariants(observation: &Observation) {
    assert!(observation.store.freezes <= observation.store.allocations);
    assert!(observation.store.peak_live <= 3);
    assert_eq!(observation.store.live_after_decode, 0);
    if observation.result.is_ok() {
        let completed_frames = observation
            .events
            .iter()
            .filter(|event| matches!(event, EventObservation::Frame { .. }))
            .count();
        assert_eq!(observation.store.allocations, completed_frames);
        assert_eq!(observation.store.freezes, completed_frames);
    }
}
