#![no_main]

mod support;

use core::convert::Infallible;

use dvd_p4_mpeg2::{
    DecodeLimits, FrameLayout, FrameStore, Mpeg2Decoder, PictureCodingExtension, PictureHeader,
    PresentationInfo, StreamPosition, VideoEvent, VideoFormat, hash_visible_frame,
};
use libfuzzer_sys::fuzz_target;

use support::{ChunkPlan, chunks, plans};

#[derive(Clone, Copy, Debug, Default)]
struct VecFrameStore;

impl FrameStore for VecFrameStore {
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
enum EventObservation {
    FormatChanged(VideoFormat),
    Picture {
        picture: PictureHeader,
        coding: PictureCodingExtension,
        layout: FrameLayout,
        slice_count: u16,
        presentation: PresentationInfo,
        visible_sha256: [u8; 32],
    },
    EndOfSequence(StreamPosition),
}

#[derive(Debug, Eq, PartialEq)]
struct Observation {
    events: Vec<EventObservation>,
    result: Result<(), String>,
}

fuzz_target!(|input: &[u8]| {
    let bytes = &input[..input.len().min(128 * 1_024)];
    let expected = observe(bytes, ChunkPlan::Whole);
    for plan in plans(bytes).into_iter().skip(1) {
        assert_eq!(observe(bytes, plan), expected, "chunk plan {plan:?}");
    }
});

fn observe(bytes: &[u8], plan: ChunkPlan) -> Observation {
    let limits = DecodeLimits {
        max_unit_bytes: 64 * 1_024,
        ..DecodeLimits::default()
    };
    let mut decoder = Mpeg2Decoder::new(limits, VecFrameStore);
    let mut events = Vec::new();
    for chunk in chunks(bytes, plan) {
        if let Err(error) = decoder.push(chunk, |event| events.push(observe_event(event))) {
            return Observation {
                events,
                result: Err(format!("{error:?}")),
            };
        }
    }
    let result = decoder
        .finish(|event| events.push(observe_event(event)))
        .map_err(|error| format!("{error:?}"));
    Observation { events, result }
}

fn observe_event(event: VideoEvent<Vec<u8>>) -> EventObservation {
    match event {
        VideoEvent::FormatChanged(format) => EventObservation::FormatChanged(format),
        VideoEvent::Picture(picture) => EventObservation::Picture {
            picture: picture.picture,
            coding: picture.coding,
            layout: picture.layout,
            slice_count: picture.slice_count,
            presentation: picture.presentation,
            visible_sha256: hash_visible_frame(picture.layout, picture.frame.as_ref())
                .expect("decoder frame matches its checked layout")
                .sha256,
        },
        VideoEvent::EndOfSequence(position) => EventObservation::EndOfSequence(position),
    }
}
