use crate::support::fixture_bits;
use fixture_bits::FixtureBits as Bits;

use crate::support;

use std::sync::{Arc, Mutex};

use crate::probes::{CountingStore, StoreCounts, TestSliceWorker};
use dvd_p4_mpeg2::{
    CodedFrameKind, CodedFrameSyntax, DecodeLimits, DecodeProfileStage, DecodeProfiler,
    Mpeg2Decoder, PictureCodingType, PresentationInfo, StreamingDecodeError, VideoEvent,
};
use support::{PullDecoderTestExt, VecFrameStore as VecStore, append_unit, fixture_bytes};

const GRAY_16_HEX: &str =
    include_str!("../../../../testdata/generated/streams/intra-16x16-gray.hex");

fn append_picture_header(
    bytes: &mut Vec<u8>,
    temporal_reference: u16,
    coding_type: PictureCodingType,
) {
    let kind = match coding_type {
        PictureCodingType::I => 1,
        PictureCodingType::P => 2,
        PictureCodingType::B => 3,
    };
    append_unit(
        bytes,
        0x00,
        &support::headers::picture_header(temporal_reference, kind),
    );
}

fn append_picture_coding_extension(bytes: &mut Vec<u8>, coding_type: PictureCodingType) {
    let codes = match coding_type {
        PictureCodingType::I => [15; 4],
        PictureCodingType::P => [1, 1, 15, 15],
        PictureCodingType::B => [1; 4],
    };
    append_unit(
        bytes,
        0xb5,
        &support::headers::coding_extension(
            codes,
            3,
            [false, true, false, false, false, false, false, true, true],
        ),
    );
}

fn append_p_picture(bytes: &mut Vec<u8>, temporal_reference: u16) {
    append_picture_header(bytes, temporal_reference, PictureCodingType::P);
    append_picture_coding_extension(bytes, PictureCodingType::P);
    let mut slice = Bits::default();
    slice.push(8, 5);
    slice.push(0, 1);
    slice.push(1, 1); // macroblock_address_increment one
    slice.push(0b001, 3); // P: forward motion, no pattern
    slice.push(1, 1); // zero horizontal motion_code
    slice.push(1, 1); // zero vertical motion_code
    append_unit(bytes, 0x01, &slice.finish_padded());
}

fn append_b_picture(bytes: &mut Vec<u8>, temporal_reference: u16, backward_only: bool) {
    append_picture_header(bytes, temporal_reference, PictureCodingType::B);
    append_picture_coding_extension(bytes, PictureCodingType::B);
    let mut slice = Bits::default();
    slice.push(8, 5);
    slice.push(0, 1);
    slice.push(1, 1); // macroblock_address_increment one
    if backward_only {
        slice.push(0b010, 3); // B: backward, no pattern
        slice.push(1, 1);
        slice.push(1, 1);
    } else {
        slice.push(0b10, 2); // B: bidirectional, no pattern
        slice.push(1, 1);
        slice.push(1, 1);
        slice.push(1, 1);
        slice.push(1, 1);
    }
    append_unit(bytes, 0x01, &slice.finish_padded());
}

fn append_malformed_b_picture(bytes: &mut Vec<u8>, temporal_reference: u16) {
    append_picture_header(bytes, temporal_reference, PictureCodingType::B);
    append_picture_coding_extension(bytes, PictureCodingType::B);
    let mut slice = Bits::default();
    slice.push(8, 5);
    slice.push(0, 1);
    slice.push(1, 1);
    slice.push(0, 9); // no Table B.4 macroblock type has this prefix
    append_unit(bytes, 0x01, &slice.finish_padded());
}

fn coded_i_p_b_b() -> Vec<u8> {
    let mut bytes = fixture_bytes(GRAY_16_HEX);
    let sequence_end = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb7])
        .expect("I fixture has sequence_end_code");
    bytes.truncate(sequence_end);
    append_p_picture(&mut bytes, 3);
    append_b_picture(&mut bytes, 1, false);
    append_b_picture(&mut bytes, 2, true);
    append_unit(&mut bytes, 0xb7, &[]);
    bytes
}

fn coded_i_p_b_then_malformed_b() -> Vec<u8> {
    let mut bytes = fixture_bytes(GRAY_16_HEX);
    let sequence_end = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb7])
        .expect("I fixture has sequence_end_code");
    bytes.truncate(sequence_end);
    append_p_picture(&mut bytes, 3);
    append_b_picture(&mut bytes, 1, false);
    append_malformed_b_picture(&mut bytes, 2);
    append_unit(&mut bytes, 0xb7, &[]);
    bytes
}

fn coded_open_i_b_p() -> Vec<u8> {
    let mut bytes = fixture_bytes(GRAY_16_HEX);
    let picture = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0x00])
        .expect("I fixture has a picture");
    let mut group = Bits::default();
    group.push(0, 1); // no drop frame
    group.push(0, 5); // hours
    group.push(0, 6); // minutes
    group.push(1, 1); // marker
    group.push(0, 6); // seconds
    group.push(0, 6); // pictures
    group.push(0, 1); // open GOP
    group.push(0, 1); // no broken link
    let mut header = Vec::new();
    append_unit(&mut header, 0xb8, &group.finish_padded());
    bytes.splice(picture..picture, header);
    let sequence_end = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb7])
        .expect("I fixture has sequence end");
    bytes.truncate(sequence_end);
    append_b_picture(&mut bytes, 1, false);
    append_p_picture(&mut bytes, 3);
    append_unit(&mut bytes, 0xb7, &[]);
    bytes
}

#[test]
fn fresh_open_gop_skips_b_without_older_anchor_and_decodes_next_p() {
    let bytes = coded_open_i_b_p();
    let expected = [(0, PictureCodingType::I), (3, PictureCodingType::P)];
    assert_eq!(decode_order(&bytes), expected);
}

#[test]
fn parallel_slice_worker_keeps_i_p_b_b_output() {
    let bytes = coded_i_p_b_b();
    let mut serial = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    let mut parallel = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    parallel.set_parallel_slice_worker(Box::new(TestSliceWorker::default()));
    let mut expected = Vec::new();
    let mut actual = Vec::new();
    serial
        .push(&bytes, |event| expected.push(event))
        .expect("serial I/P/B/B");
    parallel
        .push(&bytes, |event| actual.push(event))
        .expect("parallel I/P/B/B");
    serial.finish(|event| expected.push(event)).unwrap();
    parallel.finish(|event| actual.push(event)).unwrap();
    assert_eq!(actual, expected);
}

fn decode_order(bytes: &[u8]) -> Vec<(u16, PictureCodingType)> {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    let mut pictures = Vec::new();
    let mut observe = |event: VideoEvent<Vec<u8>>| {
        if let VideoEvent::Frame(picture) = event {
            assert!(picture.frame.iter().all(|sample| *sample == 128));
            pictures.push((
                picture.syntax.first_picture().header.temporal_reference,
                picture.syntax.first_picture().header.coding_type,
            ));
        }
    };
    decoder.push(bytes, &mut observe).expect("whole stream");
    decoder.finish(&mut observe).expect("complete sequence");
    pictures
}

#[test]
fn coded_i_p_b_b_is_published_as_i_b_b_p() {
    let bytes = coded_i_p_b_b();
    let expected = [
        (0, PictureCodingType::I),
        (1, PictureCodingType::B),
        (2, PictureCodingType::B),
        (3, PictureCodingType::P),
    ];
    assert_eq!(decode_order(&bytes), expected);
}

#[derive(Default)]
struct CompletionProbe {
    coded: Vec<(u16, CodedFrameKind)>,
    picture_work_calls: u32,
    picture_starts: u32,
}

impl DecodeProfiler for CompletionProbe {
    fn picture_started(&mut self) {
        self.picture_starts += 1;
    }

    fn begin(&mut self, _stage: DecodeProfileStage) {}

    fn end(&mut self, stage: DecodeProfileStage) {
        self.picture_work_calls += u32::from(stage == DecodeProfileStage::PictureWork);
    }

    fn frame_completed(&mut self, syntax: &CodedFrameSyntax, _presentation: PresentationInfo) {
        self.coded.push((
            syntax.first_picture().header.temporal_reference,
            syntax.kind().unwrap(),
        ));
    }
}

#[test]
fn picture_work_is_attributed_in_coded_order_before_reordering() {
    let bytes = coded_i_p_b_b();
    let mut decoder = Mpeg2Decoder::new_profiled(
        DecodeLimits::default(),
        VecStore,
        CompletionProbe::default(),
    );
    let mut output = Vec::new();
    let mut observe = |event| {
        if let VideoEvent::Frame(frame) = event {
            output.push(frame.syntax.first_picture().header.temporal_reference);
        }
    };
    decoder.push(&bytes, &mut observe).unwrap();
    decoder.finish(&mut observe).unwrap();
    assert_eq!(
        decoder.profiler().coded,
        [
            (0, CodedFrameKind::I),
            (3, CodedFrameKind::P),
            (1, CodedFrameKind::B),
            (2, CodedFrameKind::B),
        ]
    );
    assert_eq!(output, [0, 1, 2, 3]);
    assert_eq!(decoder.profiler().picture_starts, 4);
    assert!(decoder.profiler().picture_work_calls >= 8);
}

#[test]
fn clean_eof_flushes_the_same_i_b_b_p_order_as_sequence_end() {
    let mut bytes = coded_i_p_b_b();
    bytes.truncate(bytes.len() - 4);
    let expected = [
        (0, PictureCodingType::I),
        (1, PictureCodingType::B),
        (2, PictureCodingType::B),
        (3, PictureCodingType::P),
    ];

    assert_eq!(decode_order(&bytes), expected);
}

#[test]
fn b_frames_are_not_retained_and_anchor_emission_is_no_copy() {
    let bytes = coded_i_p_b_b();
    let counts = Arc::new(Mutex::new(StoreCounts::default()));
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let mut observations = Vec::new();
    decoder
        .push(&bytes, |event| {
            if let VideoEvent::Frame(picture) = event {
                observations.push((
                    picture.syntax.first_picture().header.coding_type,
                    Arc::strong_count(&picture.frame.0),
                ));
            }
        })
        .expect("stream decodes");
    decoder
        .finish(|event| {
            if let VideoEvent::Frame(picture) = event {
                observations.push((
                    picture.syntax.first_picture().header.coding_type,
                    Arc::strong_count(&picture.frame.0),
                ));
            }
        })
        .expect("stream finishes");

    assert_eq!(
        observations,
        [
            (PictureCodingType::I, 2),
            (PictureCodingType::B, 1),
            (PictureCodingType::B, 1),
            (PictureCodingType::P, 1),
        ]
    );
    let counts = counts.lock().expect("counts lock");
    assert_eq!((counts.allocations, counts.freezes), (4, 4));
}

#[test]
fn failed_b_candidate_is_not_frozen_and_does_not_flush_the_future_anchor() {
    let bytes = coded_i_p_b_then_malformed_b();
    let counts = Arc::new(Mutex::new(StoreCounts::default()));
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let mut emitted = Vec::new();
    let result = decoder.push(&bytes, |event| {
        if let VideoEvent::Frame(picture) = event {
            emitted.push(picture.syntax.first_picture().header.temporal_reference);
        }
    });

    assert!(matches!(
        result,
        Err(StreamingDecodeError::PredictedSlice(_))
    ));
    assert_eq!(emitted, [0, 1]);
    let counts = counts.lock().expect("counts lock");
    assert_eq!((counts.allocations, counts.freezes), (4, 3));
}

#[test]
fn missing_future_anchor_is_rejected_before_frame_allocation() {
    let source = fixture_bytes(GRAY_16_HEX);
    let first_picture = source
        .windows(4)
        .position(|window| window == [0, 0, 1, 0x00])
        .expect("fixture has a picture");
    // The stream grammar itself rejects B as the first coded picture after a
    // sequence header, before the frame store can be consulted.
    let mut bytes = source[..first_picture].to_vec();
    append_b_picture(&mut bytes, 1, false);
    append_unit(&mut bytes, 0xb7, &[]);

    let counts = Arc::new(Mutex::new(StoreCounts::default()));
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let result = decoder.push(&bytes, |_| {});
    assert!(matches!(result, Err(StreamingDecodeError::Stream(_))));
    assert_eq!(counts.lock().expect("counts lock").allocations, 0);
}

#[test]
fn low_delay_rejects_b_before_allocating_it() {
    let mut bytes = coded_i_p_b_b();
    let sequence_extension = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb5])
        .expect("fixture has a sequence extension");
    bytes[sequence_extension + 4 + 5] |= 0x80; // low_delay at extension bit 40

    let counts = Arc::new(Mutex::new(StoreCounts::default()));
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let mut pictures = Vec::new();
    let result = decoder.push(&bytes, |event| {
        if let VideoEvent::Frame(picture) = event {
            pictures.push(picture.syntax.first_picture().header.coding_type);
        }
    });

    assert!(matches!(result, Err(StreamingDecodeError::Stream(_))));
    assert_eq!(pictures, [PictureCodingType::I, PictureCodingType::P]);
    let counts = counts.lock().expect("counts lock");
    assert_eq!((counts.allocations, counts.freezes), (2, 2));
}
