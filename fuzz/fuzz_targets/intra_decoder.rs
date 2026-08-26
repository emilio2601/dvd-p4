#![no_main]

use core::convert::Infallible;

use dvd_p4_mpeg2::{
    DecodeLimits, FrameLayout, FrameStore, Mpeg2Decoder, VideoEvent, hash_visible_frame,
};
use libfuzzer_sys::fuzz_target;

#[derive(Clone, Copy, Debug, Default)]
struct BoundedAllocator;

impl FrameStore for BoundedAllocator {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = Infallible;

    fn allocate(&mut self, layout: FrameLayout) -> Result<Self::WritableFrame, Self::Error> {
        Ok(vec![0; layout.allocation_len()])
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        frame
    }
}

#[derive(Debug, Eq, PartialEq)]
struct FrameObservation {
    temporal_reference: u16,
    dimensions: (u16, u16),
    slice_count: u16,
    visible_sha256: [u8; 32],
}

#[derive(Debug, Eq, PartialEq)]
struct Observation {
    frames: Vec<FrameObservation>,
    result: Result<(), String>,
}

fuzz_target!(|input: &[u8]| {
    let bytes = &input[..input.len().min(128 * 1_024)];
    let whole = observe(bytes, bytes.len().max(1));
    let chunk_bytes = bytes
        .first()
        .map_or(1, |control| usize::from(*control % 127) + 1);
    assert_eq!(observe(bytes, chunk_bytes), whole);
});

fn observe(bytes: &[u8], chunk_bytes: usize) -> Observation {
    let limits = DecodeLimits {
        max_unit_bytes: 64 * 1_024,
        ..DecodeLimits::default()
    };
    let mut decoder = Mpeg2Decoder::new(limits, BoundedAllocator);
    let mut frames = Vec::new();
    for chunk in bytes.chunks(chunk_bytes) {
        if let Err(error) = decoder.push(chunk, |event| {
            if let VideoEvent::Picture(picture) = event {
                frames.push(FrameObservation {
                    temporal_reference: picture.picture.temporal_reference,
                    dimensions: (picture.layout.visible_width, picture.layout.visible_height),
                    slice_count: picture.slice_count,
                    visible_sha256: hash_visible_frame(picture.layout, picture.frame.as_ref())
                        .expect("decoder frame matches its checked layout")
                        .sha256,
                });
            }
        }) {
            return Observation {
                frames,
                result: Err(format!("{error:?}")),
            };
        }
    }
    let result = decoder
        .finish(|event| {
            if let VideoEvent::Picture(picture) = event {
                frames.push(FrameObservation {
                    temporal_reference: picture.picture.temporal_reference,
                    dimensions: (picture.layout.visible_width, picture.layout.visible_height),
                    slice_count: picture.slice_count,
                    visible_sha256: hash_visible_frame(picture.layout, picture.frame.as_ref())
                        .expect("decoder frame matches its checked layout")
                        .sha256,
                });
            }
        })
        .map_err(|error| format!("{error:?}"));
    Observation { frames, result }
}
