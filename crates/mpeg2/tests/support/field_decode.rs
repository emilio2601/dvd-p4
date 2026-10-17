//! Whole-stream driver for field semantic tests. Partitioning belongs to streaming.
use crate::probes::{CountingStore, SharedFrame, StoreCounts};
use crate::support::PullDecoderTestExt;
use core::convert::Infallible;
use dvd_p4_mpeg2::{DecodeLimits, DecodedFrame, Mpeg2Decoder, StreamingDecodeError, VideoEvent};
use std::sync::{Arc, Mutex};

pub type Counts = Arc<Mutex<StoreCounts>>;
type FieldDecode = (
    Vec<DecodedFrame<SharedFrame>>,
    Counts,
    Option<StreamingDecodeError<Infallible>>,
);

pub fn new_counts() -> Counts {
    Arc::new(Mutex::new(StoreCounts::default()))
}

pub fn decode_fields(bytes: &[u8]) -> FieldDecode {
    let counts = new_counts();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let mut frames = Vec::new();
    let mut observe = |event| {
        if let VideoEvent::Frame(frame) = event {
            frames.push(frame);
        }
    };
    let error = decoder
        .push(bytes, &mut observe)
        .and_then(|()| decoder.finish(&mut observe))
        .err();
    (frames, counts, error)
}
