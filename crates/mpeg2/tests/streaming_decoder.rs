mod support;

use core::convert::Infallible;
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use dvd_p4_mpeg2::{
    ColourPrimaries, DecodeError, DecodeLimits, DecodeStatus, DecodedFrame, ExactFrameRate,
    FinishProgress, FrameAllocation, FrameLayout, FrameStore, IntraDcPrecision,
    IntraSliceDecodeError, MalformedError, MalformedKind, MatrixCoefficients, Mpeg2Decoder,
    ParallelSliceError, ParallelSliceJob, ParallelSliceResult, ParallelSliceWorker,
    PictureDuration, PresentationCadence, ScalarInverseDct, ScalarInverseQuantization,
    ScalarMotionCompensation, SequenceVideoFormat, StreamEndReason, StreamPosition,
    StreamingDecodeError, SyntaxContext, SyntaxField, TransferCharacteristics, VideoEvent,
};
use support::PullDecoderTestExt;

const GRAY_16_HEX: &str = include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex");
const CUSTOM_MATRIX_16_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-16x16-custom-matrix.hex");
const PICTURE_QUANTIZATION_16_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-16x16-picture-quantization.hex");
const MULTISLICE_32_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-32x32-multislice.hex");
const TRUNCATED_LATER_SLICE_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-truncated-later-slice.hex");
const MALFORMED_LATER_SLICE_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-malformed-later-slice.hex");
const COVERAGE_GAP_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-coverage-gap.hex");
const OVERLAP_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-overlap.hex");
const ALTERNATE_SCAN_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-alternate-scan.m2v");
const ALTERNATE_VLC_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-alternate-vlc.m2v");
const DC_PRECISION_9_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-dc-precision-9.m2v");
const DC_PRECISION_10_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-dc-precision-10.m2v");
const DC_PRECISION_11_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-dc-precision-11.m2v");
const PROGRESSIVE_P_MOTION_32_HEX: &str =
    include_str!("../../../testdata/generated/streams/progressive-p-32x32-motion.hex");

#[derive(Clone, Copy, Debug, Default)]
struct VecFrameStore;

impl FrameStore for VecFrameStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = Infallible;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0xee;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        frame
    }
}

#[derive(Clone, Debug)]
struct ArcFrame(Arc<Vec<u8>>);

impl AsRef<[u8]> for ArcFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Clone, Copy, Debug)]
struct ArcStore;

impl FrameStore for ArcStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = ArcFrame;
    type Error = Infallible;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        ArcFrame(Arc::new(frame))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OwnedPicture {
    temporal_reference: u16,
    non_linear_quantizer_scale: bool,
    layout: FrameLayout,
    frame: Vec<u8>,
    slice_count: u16,
}

impl OwnedPicture {
    fn from_decoded(picture: DecodedFrame<Vec<u8>>) -> Self {
        Self {
            temporal_reference: picture.syntax.first_picture().header.temporal_reference,
            non_linear_quantizer_scale: picture.syntax.first_picture().coding.flags.q_scale_type(),
            layout: picture.layout,
            frame: picture.frame,
            slice_count: picture.syntax.first_picture().slice_count,
        }
    }
}

fn record_picture(event: VideoEvent<Vec<u8>>, pictures: &mut Vec<OwnedPicture>) {
    if let VideoEvent::Frame(picture) = event {
        pictures.push(OwnedPicture::from_decoded(picture));
    }
}

#[test]
fn streams_all_progressive_intra_coding_variants() {
    for (fixture, precision, alternate_vlc, alternate_scan) in [
        (ALTERNATE_SCAN_32, IntraDcPrecision::EightBit, false, true),
        (ALTERNATE_VLC_32, IntraDcPrecision::EightBit, true, false),
        (DC_PRECISION_9_32, IntraDcPrecision::NineBit, false, false),
        (DC_PRECISION_10_32, IntraDcPrecision::TenBit, false, false),
        (
            DC_PRECISION_11_32,
            IntraDcPrecision::ElevenBit,
            false,
            false,
        ),
    ] {
        let events = decode_events(fixture);
        let picture = events
            .iter()
            .find_map(|event| match event {
                VideoEvent::Frame(picture) => Some(picture),
                _ => None,
            })
            .expect("complete variant fixture emits a picture");

        assert_eq!(
            picture.syntax.first_picture().coding.intra_dc_precision,
            precision
        );
        assert_eq!(
            picture
                .syntax
                .first_picture()
                .coding
                .flags
                .intra_vlc_format(),
            alternate_vlc
        );
        assert_eq!(
            picture.syntax.first_picture().coding.flags.alternate_scan(),
            alternate_scan
        );
        assert_eq!(
            (picture.layout.visible_width, picture.layout.visible_height),
            (32, 32)
        );
        assert_eq!(picture.syntax.first_picture().slice_count, 2);

        if precision == IntraDcPrecision::EightBit {
            assert!(picture.frame.iter().any(|sample| *sample != 128));
        } else {
            assert!(picture.frame[..1_024].iter().all(|sample| *sample == 100));
            assert!(
                picture.frame[1_024..1_280]
                    .iter()
                    .all(|sample| *sample == 110)
            );
            assert!(picture.frame[1_280..].iter().all(|sample| *sample == 120));
        }
    }
}

#[test]
fn streams_picture_matrix_updates_and_non_linear_scale_across_all_boundaries() {
    let bytes = fixture_bytes(PICTURE_QUANTIZATION_16_HEX);
    let (expected, result) = decode_chunks(&[&bytes]);
    result.expect("independent two-picture quantization stream is complete");
    assert_eq!(expected.len(), 2);

    for (index, picture) in expected.iter().enumerate() {
        assert_eq!(
            picture.temporal_reference,
            u16::try_from(index).expect("two-picture fixture index fits a temporal reference")
        );
        assert!(picture.non_linear_quantizer_scale);
        assert_eq!(picture.slice_count, 1);
        let shaped_rows = [
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 145, 111, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 145, 111, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
        ];
        for (row_index, row) in picture.frame[..128].as_chunks::<16>().0.iter().enumerate() {
            assert_eq!(&row[..8], &shaped_rows[row_index % 8]);
            assert_eq!(&row[8..], &[128; 8]);
        }
        assert!(picture.frame[128..].iter().all(|sample| *sample == 128));
    }
    assert_eq!(
        expected[0].frame, expected[1].frame,
        "the picture-level matrix update persists into the next picture"
    );

    for split in 0..=bytes.len() {
        let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
        result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    let (actual, result) = decode_chunks(&byte_chunks);
    result.expect("single-byte quantization-control chunks are valid");
    assert_eq!(actual, expected);

    for seed in 0..32_u32 {
        let mut state = seed.wrapping_add(1);
        let mut position = 0_usize;
        let mut chunks = Vec::new();
        while position < bytes.len() {
            state = state.wrapping_mul(22_695_477).wrapping_add(1);
            let end = position
                .saturating_add((state as usize % 17) + 1)
                .min(bytes.len());
            chunks.push(&bytes[position..end]);
            position = end;
        }
        let (actual, result) = decode_chunks(&chunks);
        result.unwrap_or_else(|error| panic!("seed {seed} changed validity: {error:?}"));
        assert_eq!(actual, expected, "seed {seed}");
    }
}

fn fixture_bytes(hex: &str) -> Vec<u8> {
    hex.split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture contains valid hexadecimal"))
        .collect()
}

#[derive(Default)]
struct GeneratedBits {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl GeneratedBits {
    fn push(&mut self, value: u32, width: u8) {
        for shift in (0..width).rev() {
            if self.bit_len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value & (1 << shift) != 0 {
                self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
            }
            self.bit_len += 1;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        while !self.bit_len.is_multiple_of(8) {
            self.push(0, 1);
        }
        self.bytes
    }
}

fn append_start_code(bytes: &mut Vec<u8>, code: u8, payload: &[u8]) {
    bytes.extend_from_slice(&[0, 0, 1, code]);
    bytes.extend_from_slice(payload);
}

fn with_sequence_display(bytes: &[u8]) -> Vec<u8> {
    let sequence_extension = bytes
        .windows(5)
        .position(|window| window[..4] == [0, 0, 1, 0xb5] && window[4] >> 4 == 1)
        .expect("fixture contains a sequence extension");
    let insertion = start_code_offsets(bytes)
        .into_iter()
        .find(|offset| *offset > sequence_extension)
        .expect("another unit follows the sequence extension");

    let mut display = GeneratedBits::default();
    display.push(2, 4); // sequence_display_extension identifier
    display.push(5, 3); // unspecified video format
    display.push(1, 1); // colour_description
    display.push(1, 8); // BT.709 primaries
    display.push(1, 8); // BT.709 transfer
    display.push(5, 8); // BT.470 B/G matrix
    display.push(720, 14);
    display.push(1, 1); // marker_bit
    display.push(480, 14);
    let display = display.finish();

    let mut result = Vec::with_capacity(bytes.len() + display.len() + 9);
    result.extend_from_slice(&bytes[..insertion]);
    // H.262 extension_and_user_data(0) permits user data before the display extension.
    append_start_code(&mut result, 0xb2, &[0x44]);
    append_start_code(&mut result, 0xb5, &display);
    result.extend_from_slice(&bytes[insertion..]);
    result
}

fn append_zero_motion_p_picture(bytes: &mut Vec<u8>, with_pattern: bool) {
    let mut picture = GeneratedBits::default();
    picture.push(1, 10); // temporal_reference
    picture.push(2, 3); // P picture
    picture.push(0xffff, 16);
    picture.push(0, 1); // full_pel_forward_vector
    picture.push(7, 3); // MPEG-2 compatibility forward_f_code
    picture.push(0, 1); // extra_bit_picture
    append_start_code(bytes, 0x00, &picture.finish());
    append_start_code(bytes, 0xb5, &[0x81, 0x1f, 0xf3, 0x41, 0x80]);

    let mut slice = GeneratedBits::default();
    slice.push(8, 5); // quantizer_scale_code
    slice.push(0, 1); // extra_bit_slice
    slice.push(1, 1); // macroblock_address_increment one
    if with_pattern {
        slice.push(0b01, 2); // P macroblock: pattern, implicit zero vector
        slice.push(0b111, 3); // Table B.9 pattern 60: four luma blocks
        for _ in 0..4 {
            slice.push(0b10, 2); // dct_coeff_first: run zero, level +1
            slice.push(0b10, 2); // dct_coeff_next: end_of_block
        }
    } else {
        slice.push(0b001, 3); // P macroblock: explicit forward vector, no pattern
        slice.push(1, 1); // zero horizontal motion_code
        slice.push(1, 1); // zero vertical motion_code
    }
    append_start_code(bytes, 0x01, &slice.finish());
}

fn intra_then_p_stream(with_pattern: bool) -> Vec<u8> {
    let mut bytes = fixture_bytes(GRAY_16_HEX);
    let sequence_end = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb7])
        .expect("fixture contains sequence_end_code");
    bytes.truncate(sequence_end);
    append_zero_motion_p_picture(&mut bytes, with_pattern);
    append_start_code(&mut bytes, 0xb7, &[]);
    bytes
}

fn p_without_reference_stream() -> Vec<u8> {
    let source = fixture_bytes(GRAY_16_HEX);
    let first_picture = source
        .windows(4)
        .position(|window| window == [0, 0, 1, 0x00])
        .expect("fixture contains its I picture");
    let mut bytes = source[..first_picture].to_vec();
    append_zero_motion_p_picture(&mut bytes, false);
    append_start_code(&mut bytes, 0xb7, &[]);
    bytes
}

fn decode_chunks(
    chunks: &[&[u8]],
) -> (
    Vec<OwnedPicture>,
    Result<(), StreamingDecodeError<Infallible>>,
) {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    let mut pictures = Vec::new();
    for chunk in chunks {
        if let Err(error) = decoder.push(chunk, |event| {
            record_picture(event, &mut pictures);
        }) {
            return (pictures, Err(error));
        }
    }
    let result = decoder.finish(|event| {
        record_picture(event, &mut pictures);
    });
    (pictures, result)
}

fn start_code_offsets(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(4)
        .enumerate()
        .filter_map(|(index, window)| (window[..3] == [0, 0, 1]).then_some(index))
        .collect()
}

fn with_progressive_repetition(
    mut bytes: Vec<u8>,
    top_field_first: bool,
    repeat_first_field: bool,
) -> Vec<u8> {
    let extension = bytes
        .windows(5)
        .position(|window| window[..4] == [0, 0, 1, 0xb5] && window[4] >> 4 == 8)
        .expect("fixture contains a picture-coding extension");
    let flags = &mut bytes[extension + 7];
    *flags &= !(0x80 | 0x02);
    if top_field_first {
        *flags |= 0x80;
    }
    if repeat_first_field {
        *flags |= 0x02;
    }
    bytes
}

fn with_zero_concealment_vector(mut bytes: Vec<u8>, marker: bool) -> Vec<u8> {
    let extension = bytes
        .windows(5)
        .position(|window| window[..4] == [0, 0, 1, 0xb5] && window[4] >> 4 == 8)
        .expect("fixture contains a picture-coding extension");
    let extension_payload = extension + 4;
    assert_eq!(
        &bytes[extension_payload..extension_payload + 5],
        &[0x8f, 0xff, 0xf3, 0x41, 0x80]
    );
    bytes[extension_payload] = 0x81; // identifier 8, forward horizontal f_code 1
    bytes[extension_payload + 1] = 0x1f; // forward vertical 1, backward horizontal 15
    bytes[extension_payload + 3] |= 0x20; // concealment_motion_vectors

    let slice = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0x01])
        .expect("fixture contains its one-row slice");
    let sequence_end = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb7])
        .expect("fixture contains sequence_end_code");
    let payload_start = slice + 4;
    let original = bytes[payload_start..sequence_end].to_vec();
    assert_eq!(original, [0x43, 0x94, 0xa5, 0x22, 0x20]);

    // The generated gray fixture has eight header/macroblock bits followed by
    // 28 independently specified neutral intra-block bits and four zero pad
    // bits. Insert Table B.10 zero codes 1, 1 and the concealment marker before
    // those blocks. The new syntax occupies 39 bits and retains one zero pad.
    let mut rebuilt = [0_u8; 5];
    let mut output_bit = 0_usize;
    for input_bit in 0..36_usize {
        if input_bit == 8 {
            for value in [true, true, marker] {
                if value {
                    rebuilt[output_bit / 8] |= 1 << (7 - output_bit % 8);
                }
                output_bit += 1;
            }
        }
        if original[input_bit / 8] & (1 << (7 - input_bit % 8)) != 0 {
            rebuilt[output_bit / 8] |= 1 << (7 - output_bit % 8);
        }
        output_bit += 1;
    }
    assert_eq!(output_bit, 39);
    bytes[payload_start..sequence_end].copy_from_slice(&rebuilt);
    bytes
}

fn decode_events(bytes: &[u8]) -> Vec<VideoEvent<Vec<u8>>> {
    decode_event_chunks(&[bytes])
}

struct TestSliceWorker {
    pending: Option<(ParallelSliceJob<Vec<u8>>, Vec<u8>)>,
    scratch: Vec<u8>,
    jobs: Arc<AtomicU32>,
}

impl ParallelSliceWorker<Vec<u8>> for TestSliceWorker {
    fn submit(
        &mut self,
        job: ParallelSliceJob<Vec<u8>>,
        payload: &[u8],
    ) -> Result<(), ParallelSliceError> {
        assert!(self.pending.is_none());
        self.jobs.fetch_add(1, Ordering::Relaxed);
        self.pending = Some((job, payload.to_vec()));
        Ok(())
    }

    fn finish(
        &mut self,
        frame: &mut [u8],
        layout: FrameLayout,
        row: u16,
    ) -> Result<ParallelSliceResult, ParallelSliceError> {
        let (job, payload) = self.pending.take().expect("one pending slice");
        assert_eq!(job.slice.macroblock_row, row);
        if self.scratch.len() != layout.allocation_len() {
            self.scratch = vec![0xdd; layout.allocation_len()];
        }
        let result = job.decode(
            &payload,
            &mut self.scratch,
            &mut ScalarInverseQuantization,
            &mut ScalarInverseDct,
            &mut ScalarMotionCompensation,
        )?;
        for (plane, lines, stride) in [
            (0, 16, layout.y_stride),
            (layout.cb_offset, 8, layout.chroma_stride),
            (layout.cr_offset, 8, layout.chroma_stride),
        ] {
            for line in 0..lines {
                let index = plane + (usize::from(row) * lines + line) * stride;
                frame[index..index + stride].copy_from_slice(&self.scratch[index..index + stride]);
            }
        }
        Ok(result)
    }

    fn reset(&mut self) {
        self.pending = None;
    }
}

#[test]
fn parallel_slice_rows_match_serial_progressive_frames() {
    for source in [MULTISLICE_32_HEX, PROGRESSIVE_P_MOTION_32_HEX] {
        let bytes = fixture_bytes(source);
        let expected = decode_events(&bytes);
        let jobs = Arc::new(AtomicU32::new(0));
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
        decoder.set_parallel_slice_worker(Box::new(TestSliceWorker {
            pending: None,
            scratch: Vec::new(),
            jobs: Arc::clone(&jobs),
        }));
        let mut actual = Vec::new();
        decoder
            .push(&bytes, |event| actual.push(event))
            .expect("parallel slice fixture");
        decoder
            .finish(|event| actual.push(event))
            .expect("parallel slice completion");
        assert_eq!(actual, expected);
        assert!(jobs.load(Ordering::Relaxed) > 0);
    }
}

fn decode_event_chunks(chunks: &[&[u8]]) -> Vec<VideoEvent<Vec<u8>>> {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    let mut events = Vec::new();
    for chunk in chunks {
        decoder
            .push(chunk, |event| events.push(event))
            .expect("fixture bytes are valid");
    }
    decoder
        .finish(|event| events.push(event))
        .expect("fixture stream is complete");
    events
}

#[test]
fn streams_and_discards_syntax_only_intra_concealment_vectors() {
    let bytes = with_zero_concealment_vector(fixture_bytes(GRAY_16_HEX), true);
    let events = decode_events(&bytes);
    let picture = events
        .iter()
        .find_map(|event| match event {
            VideoEvent::Frame(picture) => Some(picture),
            VideoEvent::FormatChanged(_) | VideoEvent::StreamEnded { .. } => None,
        })
        .expect("complete concealment syntax still emits the intact I-picture");

    assert!(
        picture
            .syntax
            .first_picture()
            .coding
            .flags
            .concealment_motion_vectors()
    );
    assert_eq!(
        picture.syntax.first_picture().coding.f_code,
        [[1, 1], [15, 15]]
    );
    assert!(picture.frame.iter().all(|sample| *sample == 128));

    let (expected, result) = decode_chunks(&[&bytes]);
    result.expect("complete concealment fixture is valid");
    for split in 0..=bytes.len() {
        let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
        result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
        assert_eq!(actual, expected, "split at byte {split}");
    }
}

#[test]
fn retains_the_i_reference_for_a_zero_motion_p_picture() {
    for with_pattern in [false, true] {
        let bytes = intra_then_p_stream(with_pattern);
        let events = decode_events(&bytes);
        let pictures: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                VideoEvent::Frame(picture) => Some(picture),
                VideoEvent::FormatChanged(_) | VideoEvent::StreamEnded { .. } => None,
            })
            .collect();
        assert_eq!(pictures.len(), 2);
        assert_eq!(
            pictures[1].syntax.first_picture().header.coding_type,
            dvd_p4_mpeg2::PictureCodingType::P
        );
        if with_pattern {
            assert!(pictures[1].frame[..256].iter().any(|sample| *sample != 128));
            assert!(pictures[1].frame[256..].iter().all(|sample| *sample == 128));
        } else {
            assert_eq!(pictures[1].frame, pictures[0].frame);
        }

        let (expected, result) = decode_chunks(&[&bytes]);
        result.expect("I-to-P stream is complete");
        for split in 0..=bytes.len() {
            let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
            result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
            assert_eq!(actual, expected, "split at byte {split}");
        }
    }
}

#[test]
fn matches_the_independent_half_pixel_p_picture() {
    let bytes = fixture_bytes(PROGRESSIVE_P_MOTION_32_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);
    result.expect("independent motion stream is complete");
    assert_eq!(pictures.len(), 2);

    let picture = &pictures[1];
    assert_eq!(picture.temporal_reference, 1);
    assert_eq!(picture.slice_count, 2);
    assert_eq!(picture.layout.allocation_len(), 1_536);

    for row_index in 0..16 {
        let row = &picture.frame[row_index * 32..(row_index + 1) * 32];
        assert_eq!(&row[..15], &[100; 15]);
        assert_eq!(&row[15..17], &[114; 2]);
        assert_eq!(&row[17..], &[128; 15]);
    }
    let transition = &picture.frame[16 * 32..17 * 32];
    assert_eq!(&transition[..16], &[100; 16]);
    assert_eq!(transition[16], 107);
    assert_eq!(&transition[17..], &[114; 15]);
    assert!(
        picture.frame[17 * 32..1_024]
            .iter()
            .all(|sample| *sample == 100)
    );

    for (offset, left) in [(1_024, 110), (1_280, 120)] {
        for row_index in 0..16 {
            let start = offset + row_index * 16;
            let row = &picture.frame[start..start + 16];
            assert_eq!(&row[..8], &[left; 8]);
            assert_eq!(&row[8..], &[if row_index < 8 { 128 } else { left }; 8]);
        }
    }

    for split in 0..=bytes.len() {
        let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
        result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
        assert_eq!(actual, pictures, "split at byte {split}");
    }
}

#[test]
fn reports_a_p_picture_without_a_reference_before_allocation() {
    let bytes = p_without_reference_stream();
    let (pictures, result) = decode_chunks(&[&bytes]);
    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::ReferenceUnavailable { .. })
    ));
}

#[test]
fn rejects_a_zero_concealment_marker_at_its_exact_bit() {
    let bytes = with_zero_concealment_vector(fixture_bytes(GRAY_16_HEX), false);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::IntraSlice(
            IntraSliceDecodeError::Syntax(DecodeError::Malformed(MalformedError {
                position: dvd_p4_mpeg2::StreamPosition {
                    byte_offset: 44,
                    bit_offset: 2,
                },
                context: SyntaxContext::MotionVector,
                kind: MalformedKind::ExpectedMarkerBit,
            }))
        ))
    ));
}

#[test]
fn emits_owned_format_picture_and_end_events_in_order() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let events = decode_events(&bytes);
    assert_eq!(events.len(), 3);

    let VideoEvent::FormatChanged(format) = events[0] else {
        panic!("first decoder event must establish the format");
    };
    assert_eq!(
        (format.layout.visible_width, format.layout.visible_height),
        (16, 16)
    );
    assert_eq!(
        format.frame_rate,
        ExactFrameRate {
            numerator: 25,
            denominator: 1,
        }
    );
    assert!(format.progressive_sequence);

    let VideoEvent::Frame(picture) = &events[1] else {
        panic!("second decoder event must own the completed picture");
    };
    assert_eq!(picture.frame.len(), picture.layout.allocation_len());
    assert!(picture.frame.iter().all(|sample| *sample == 128));
    assert!(matches!(events[2], VideoEvent::StreamEnded { .. }));
}

#[test]
fn clean_eof_completes_the_picture_and_emits_an_implicit_end() {
    let mut bytes = fixture_bytes(GRAY_16_HEX);
    let sequence_end = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb7])
        .expect("fixture contains sequence_end_code");
    bytes.truncate(sequence_end);

    let events = decode_events(&bytes);
    assert_eq!(events.len(), 3);
    assert!(matches!(events[0], VideoEvent::FormatChanged(_)));
    assert!(matches!(events[1], VideoEvent::Frame(_)));
    assert_eq!(
        events[2],
        VideoEvent::StreamEnded {
            position: StreamPosition::byte(bytes.len() as u64),
            reason: StreamEndReason::CleanEof,
        }
    );

    for split in 0..=bytes.len() {
        assert_eq!(
            decode_event_chunks(&[&bytes[..split], &bytes[split..]]),
            events,
            "split at byte {split}"
        );
    }
}

#[test]
fn publishes_sequence_display_metadata_in_one_complete_format_event() {
    let bytes = with_sequence_display(&fixture_bytes(GRAY_16_HEX));
    let events = decode_events(&bytes);
    assert_eq!(events.len(), 3);

    let VideoEvent::FormatChanged(format) = events[0] else {
        panic!("format must be published before the picture");
    };
    let display = format
        .sequence_display
        .expect("sequence display metadata must reach the public format");
    assert_eq!(display.video_format, SequenceVideoFormat::Unspecified);
    let colour = display
        .colour_description
        .expect("explicit colour metadata must be retained");
    assert_eq!(colour.primaries, ColourPrimaries::Bt709);
    assert_eq!(
        colour.transfer_characteristics,
        TransferCharacteristics::Bt709
    );
    assert_eq!(
        colour.matrix_coefficients,
        MatrixCoefficients::Bt470SystemsBg
    );
    assert_eq!(
        (
            display.display_horizontal_size,
            display.display_vertical_size,
        ),
        (720, 480)
    );
    assert!(matches!(events[1], VideoEvent::Frame(_)));
    assert!(matches!(events[2], VideoEvent::StreamEnded { .. }));

    for split in 0..=bytes.len() {
        let actual = decode_event_chunks(&[&bytes[..split], &bytes[split..]]);
        assert_eq!(actual, events, "split at byte {split}");
    }
}

#[test]
fn repeated_identical_sequence_does_not_report_a_format_change() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let picture_start = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0])
        .expect("fixture contains a picture start");
    let mut repeated = Vec::with_capacity(bytes.len() + picture_start);
    repeated.extend_from_slice(&bytes[..picture_start]);
    repeated.extend_from_slice(&bytes[..picture_start]);
    repeated.extend_from_slice(&bytes[picture_start..]);

    let events = decode_events(&repeated);
    assert_eq!(events.len(), 3);
    assert!(matches!(events[0], VideoEvent::FormatChanged(_)));
    assert!(matches!(events[1], VideoEvent::Frame(_)));
    assert!(matches!(events[2], VideoEvent::StreamEnded { .. }));
}

#[test]
fn completed_frame_handles_remain_owned_and_share_without_pixel_copies() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), ArcStore);
    let mut frames = Vec::new();
    decoder
        .push(&bytes, |event| {
            if let VideoEvent::Frame(picture) = event {
                frames.push(picture.frame);
            }
        })
        .expect("fixture bytes are valid");
    decoder
        .finish(|event| {
            if let VideoEvent::Frame(picture) = event {
                frames.push(picture.frame);
            }
        })
        .expect("fixture stream is complete");

    assert_eq!(frames.len(), 1);
    let retained = frames[0].clone();
    assert!(Arc::ptr_eq(&frames[0].0, &retained.0));
    assert_eq!(frames[0].as_ref(), &[128; 384]);
}

#[test]
fn main_level_progressive_sequence_rejects_repeat_first_field() {
    let base = fixture_bytes(GRAY_16_HEX);
    let events = decode_events(&with_progressive_repetition(base.clone(), false, false));
    let picture = events
        .iter()
        .find_map(|event| match event {
            VideoEvent::Frame(picture) => Some(picture),
            VideoEvent::FormatChanged(_) | VideoEvent::StreamEnded { .. } => None,
        })
        .expect("fixture emits one picture");
    assert_eq!(
        picture.presentation.cadence,
        PresentationCadence::ProgressiveFrames { count: 1 }
    );
    assert_eq!(
        picture.presentation.duration,
        PictureDuration {
            numerator: 1,
            denominator: 25,
        }
    );

    for top_field_first in [false, true] {
        let bytes = with_progressive_repetition(base.clone(), top_field_first, true);
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
        let mut pictures = 0;
        let error = decoder
            .push(&bytes, |event| {
                if matches!(event, VideoEvent::Frame(_)) {
                    pictures += 1;
                }
            })
            .expect_err("25 Hz progressive Main Profile cannot repeat a frame");
        assert!(matches!(
            error,
            StreamingDecodeError::Stream(DecodeError::Malformed(MalformedError {
                position: StreamPosition {
                    byte_offset: 37,
                    bit_offset: 6,
                },
                context: SyntaxContext::PictureSubset,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::RepeatFirstField,
                    expected: 0,
                    actual: 1,
                },
            }))
        ));
        assert_eq!(pictures, 0);
    }
}

#[test]
fn reconstructs_the_complete_16_by_16_picture() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);
    result.expect("independent 16x16 stream is complete");

    assert_eq!(pictures.len(), 1);
    let picture = &pictures[0];
    assert_eq!(picture.temporal_reference, 0);
    assert_eq!(picture.slice_count, 1);
    assert_eq!(
        (
            picture.layout.visible_width,
            picture.layout.visible_height,
            picture.layout.coded_width,
            picture.layout.coded_height,
        ),
        (16, 16, 16, 16)
    );
    assert_eq!(picture.frame.len(), 384);
    assert!(picture.frame.iter().all(|sample| *sample == 128));
}

#[test]
fn streams_a_custom_matrix_picture_at_arbitrary_chunk_boundaries() {
    let bytes = fixture_bytes(CUSTOM_MATRIX_16_HEX);
    let (expected, result) = decode_chunks(&[&bytes]);
    result.expect("independent custom-matrix stream is complete");
    assert_eq!(expected.len(), 1);

    let picture = &expected[0];
    assert_eq!(picture.slice_count, 1);
    let shaped_row = [197, 187, 167, 142, 114, 89, 69, 59];
    for row in picture.frame[..128].as_chunks::<16>().0 {
        assert_eq!(&row[..8], &shaped_row);
        assert_eq!(&row[8..], &[128; 8]);
    }
    assert!(picture.frame[128..].iter().all(|sample| *sample == 128));

    for split in 0..=bytes.len() {
        let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
        result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    let (actual, result) = decode_chunks(&byte_chunks);
    result.expect("single-byte custom-matrix chunks are valid");
    assert_eq!(actual, expected);

    for seed in 0..32_u32 {
        let mut state = seed.wrapping_add(1);
        let mut position = 0_usize;
        let mut chunks = Vec::new();
        while position < bytes.len() {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let end = position
                .saturating_add((state as usize % 13) + 1)
                .min(bytes.len());
            chunks.push(&bytes[position..end]);
            position = end;
        }
        let (actual, result) = decode_chunks(&chunks);
        result.unwrap_or_else(|error| panic!("seed {seed} changed validity: {error:?}"));
        assert_eq!(actual, expected, "seed {seed}");
    }
}

#[test]
fn reconstructs_all_32_by_32_slices_with_dc_reset_and_carry() {
    let bytes = fixture_bytes(MULTISLICE_32_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);
    result.expect("independent multislice stream is complete");

    assert_eq!(pictures.len(), 1);
    let picture = &pictures[0];
    assert_eq!(picture.slice_count, 3);
    assert_eq!(picture.layout.allocation_len(), 1_536);

    for (row_index, row) in picture.frame[..1_024]
        .as_chunks::<32>()
        .0
        .iter()
        .enumerate()
    {
        let expected_left = 100;
        let expected_right = if row_index < 16 { 128 } else { 100 };
        assert_eq!(&row[..16], &[expected_left; 16]);
        assert_eq!(&row[16..], &[expected_right; 16]);
    }
    for (row_index, row) in picture.frame[1_024..1_280]
        .as_chunks::<16>()
        .0
        .iter()
        .enumerate()
    {
        let expected_right = if row_index < 8 { 128 } else { 110 };
        assert_eq!(&row[..8], &[110; 8]);
        assert_eq!(&row[8..], &[expected_right; 8]);
    }
    for (row_index, row) in picture.frame[1_280..]
        .as_chunks::<16>()
        .0
        .iter()
        .enumerate()
    {
        let expected_right = if row_index < 8 { 128 } else { 120 };
        assert_eq!(&row[..8], &[120; 8]);
        assert_eq!(&row[8..], &[expected_right; 8]);
    }
}

#[test]
fn emits_only_when_the_non_slice_boundary_code_is_observed() {
    let bytes = fixture_bytes(MULTISLICE_32_HEX);
    let sequence_end_offset = *start_code_offsets(&bytes)
        .last()
        .expect("fixture contains a sequence end");
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    let mut pictures = Vec::new();

    decoder
        .push(&bytes[..sequence_end_offset + 3], |event| {
            record_picture(event, &mut pictures);
        })
        .expect("a pending start-code prefix is valid while streaming");
    assert!(pictures.is_empty());

    decoder
        .push(
            &bytes[sequence_end_offset + 3..sequence_end_offset + 4],
            |event| {
                record_picture(event, &mut pictures);
            },
        )
        .expect("the sequence-end code closes and retains the delayed anchor");
    assert!(pictures.is_empty());

    decoder
        .push(&bytes[sequence_end_offset + 4..], |event| {
            record_picture(event, &mut pictures);
        })
        .expect("the fixture has no remaining bytes");
    decoder
        .finish(|event| record_picture(event, &mut pictures))
        .expect("processing sequence end publishes the delayed anchor");
    assert_eq!(pictures.len(), 1);
}

#[test]
fn reconstruction_is_invariant_at_every_chunk_boundary() {
    let bytes = fixture_bytes(MULTISLICE_32_HEX);
    let (expected, result) = decode_chunks(&[&bytes]);
    result.expect("fixture is valid");

    for split in 0..=bytes.len() {
        let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
        result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    let (actual, result) = decode_chunks(&byte_chunks);
    result.expect("single-byte chunks are valid");
    assert_eq!(actual, expected);

    for seed in 0..64_u32 {
        let mut state = seed.wrapping_add(1);
        let mut position = 0_usize;
        let mut chunks = Vec::new();
        while position < bytes.len() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let end = position
                .saturating_add((state as usize % 11) + 1)
                .min(bytes.len());
            chunks.push(&bytes[position..end]);
            position = end;
        }
        let (actual, result) = decode_chunks(&chunks);
        result.unwrap_or_else(|error| panic!("seed {seed} changed validity: {error:?}"));
        assert_eq!(actual, expected, "seed {seed}");
    }
}

#[test]
fn truncated_later_slice_discards_the_current_picture() {
    let bytes = fixture_bytes(TRUNCATED_LATER_SLICE_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::IntraSlice(
            IntraSliceDecodeError::Syntax(DecodeError::Incomplete(_))
        ))
    ));
}

#[test]
fn malformed_later_slice_discards_the_current_picture() {
    let bytes = fixture_bytes(MALFORMED_LATER_SLICE_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::IntraSlice(
            IntraSliceDecodeError::Syntax(DecodeError::Malformed(MalformedError {
                context: SyntaxContext::Macroblock,
                kind: MalformedKind::NonZeroPadding,
                ..
            }))
        ))
    ));
}

#[test]
fn rejects_an_irreversible_gap_before_decoding_the_later_slice() {
    let bytes = fixture_bytes(COVERAGE_GAP_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Stream(DecodeError::Malformed(
            MalformedError {
                context: SyntaxContext::PictureData,
                kind: MalformedKind::MissingMacroblocks {
                    first_address: 1,
                    count: 1,
                },
                ..
            }
        )))
    ));
}

#[test]
fn rejects_slice_overlap_before_reconstructing_it() {
    let bytes = fixture_bytes(OVERLAP_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Stream(DecodeError::Malformed(
            MalformedError {
                context: SyntaxContext::PictureData,
                kind: MalformedKind::OverlappingSlice {
                    first_address: 0,
                    next_uncovered_address: 1,
                },
                ..
            }
        )))
    ));
}

#[test]
fn reports_missing_tail_coverage_at_the_picture_boundary() {
    let bytes = fixture_bytes(MULTISLICE_32_HEX);
    let offsets = start_code_offsets(&bytes);
    let mut missing_tail = Vec::new();
    missing_tail.extend_from_slice(&bytes[..offsets[5]]);
    missing_tail.extend_from_slice(&bytes[offsets[7]..]);

    let (pictures, result) = decode_chunks(&[&missing_tail]);
    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Stream(DecodeError::Malformed(
            MalformedError {
                context: SyntaxContext::PictureData,
                kind: MalformedKind::MissingMacroblocks {
                    first_address: 1,
                    count: 3,
                },
                ..
            }
        )))
    ));
}

#[derive(Clone, Copy, Debug)]
struct RejectingFrameStore;

impl FrameStore for RejectingFrameStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = &'static str;

    fn try_allocate(
        &mut self,
        _layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        Err("fixture allocation failure")
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        frame
    }
}

struct TemporarilyExhaustedStore {
    unavailable_attempts: u8,
}

impl FrameStore for TemporarilyExhaustedStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = Infallible;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<FrameAllocation<Self::WritableFrame>, Self::Error> {
        if self.unavailable_attempts != 0 {
            self.unavailable_attempts -= 1;
            Ok(FrameAllocation::TemporarilyUnavailable)
        } else {
            Ok(FrameAllocation::Ready(vec![0xee; layout.allocation_len()]))
        }
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        frame
    }
}

#[test]
fn pull_decoder_retries_temporary_frame_exhaustion_without_consuming_input() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let mut decoder = Mpeg2Decoder::new(
        DecodeLimits::default(),
        TemporarilyExhaustedStore {
            unavailable_attempts: 2,
        },
    );
    let mut offset = 0;
    let mut events = Vec::new();
    let blocked_offset = loop {
        let progress = decoder
            .step(&bytes[offset..])
            .expect("fixture syntax and allocation policy are valid");
        offset += progress.consumed;
        match progress.status {
            DecodeStatus::Event(event) => events.push(event),
            DecodeStatus::NeedFrame(layout) => {
                assert_eq!((layout.visible_width, layout.visible_height), (16, 16));
                break offset;
            }
            DecodeStatus::NeedInput => panic!("fixture contains a pending allocation boundary"),
        }
    };

    let blocked = decoder
        .step(&bytes[offset..])
        .expect("temporary exhaustion is resumable");
    assert_eq!(blocked.consumed, 0);
    assert!(matches!(blocked.status, DecodeStatus::NeedFrame(_)));
    assert_eq!(offset, blocked_offset);

    while offset < bytes.len() {
        let progress = decoder
            .step(&bytes[offset..])
            .expect("retry succeeds without resubmitting consumed bytes");
        offset += progress.consumed;
        match progress.status {
            DecodeStatus::Event(event) => events.push(event),
            DecodeStatus::NeedInput => assert_eq!(offset, bytes.len()),
            DecodeStatus::NeedFrame(_) => panic!("store becomes ready on the third attempt"),
        }
    }
    loop {
        match decoder.finish_step().expect("fixture finishes cleanly") {
            FinishProgress::Event(event) => events.push(event),
            FinishProgress::Finished => break,
            FinishProgress::NeedFrame(_) => panic!("allocated frame remains available"),
        }
    }
    assert!(
        events
            .iter()
            .any(|event| matches!(event, VideoEvent::Frame(_)))
    );
    assert!(matches!(
        events.last(),
        Some(VideoEvent::StreamEnded {
            reason: StreamEndReason::SequenceEndCode,
            ..
        })
    ));
}

#[test]
fn propagates_caller_allocation_failure_without_emission() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), RejectingFrameStore);
    let mut emitted = false;
    let result = decoder.push(&bytes, |event| {
        if matches!(event, VideoEvent::Frame(_)) {
            emitted = true;
        }
    });

    assert!(!emitted);
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Allocation {
            error: "fixture allocation failure",
            ..
        })
    ));
}


#[test]
fn container_boundary_releases_intra_without_eof_or_duplicate_and_keeps_p_references() {
    let bytes = fixture_bytes(PROGRESSIVE_P_MOTION_32_HEX);
    let second = start_code_offsets(&bytes)
        .into_iter()
        .filter(|&at| bytes[at + 3] == 0)
        .nth(1)
        .unwrap();
    let expected = decode_events(&bytes);
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    let mut actual = Vec::new();
    decoder
        .push(&bytes[..second], |event| actual.push(event))
        .unwrap();
    assert!(!actual.iter().any(|e| matches!(e, VideoEvent::Frame(_))));
    assert!(
        decoder
            .release_intra_picture(|event| actual.push(event))
            .unwrap()
    );
    assert_eq!(
        actual
            .iter()
            .filter(|e| matches!(e, VideoEvent::Frame(_)))
            .count(),
        1
    );
    assert!(
        !decoder
            .release_intra_picture(|event| actual.push(event))
            .unwrap()
    );
    decoder
        .push(&bytes[second..], |event| actual.push(event))
        .unwrap();
    decoder.finish(|event| actual.push(event)).unwrap();
    assert_eq!(actual, expected);
}


#[test]
fn container_hint_keeps_reordered_and_incomplete_pictures_on_the_normal_path() {
    let mut bytes = fixture_bytes(GRAY_16_HEX);
    bytes.truncate(bytes.len() - 4); // omit sequence end
    let picture = start_code_offsets(&bytes)
        .into_iter()
        .find(|&at| bytes[at + 3] == 0)
        .unwrap();
    bytes[picture + 5] |= 0x40; // temporal_reference = 1, H.262 6.2.3
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    decoder.push(&bytes, |_| {}).unwrap();
    assert!(
        !decoder
            .release_intra_picture(|_| panic!("no early output"))
            .unwrap()
    );
    let mut frames = 0;
    decoder
        .finish(|event| frames += usize::from(matches!(event, VideoEvent::Frame(_))))
        .unwrap();
    assert_eq!(frames, 1);

    let mut bytes = fixture_bytes(GRAY_16_HEX);
    bytes.truncate(bytes.len() - 4);
    bytes.extend([0, 0, 1]); // start code split across sectors
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    decoder.push(&bytes, |_| {}).unwrap();
    assert!(
        !decoder
            .release_intra_picture(|_| panic!("no early output"))
            .unwrap()
    );
    decoder.push(&[0xb7], |_| {}).unwrap();
    decoder.finish(|_| {}).unwrap();
}


#[test]
fn container_boundary_also_releases_picture_before_pending_sequence_end_unit() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    let mut frames = 0;
    decoder
        .push(&bytes, |event| {
            frames += usize::from(matches!(event, VideoEvent::Frame(_)));
        })
        .unwrap();
    assert_eq!(frames, 0);
    assert!(
        decoder
            .release_intra_picture(
                |event| frames += usize::from(matches!(event, VideoEvent::Frame(_)))
            )
            .unwrap()
    );
    assert_eq!(frames, 1);
    decoder
        .finish(|event| frames += usize::from(matches!(event, VideoEvent::Frame(_))))
        .unwrap();
    assert_eq!(frames, 1);
}


#[test]
fn false_container_boundary_followed_by_more_slices_returns_an_error() {
    let mut bytes = fixture_bytes(GRAY_16_HEX);
    bytes.truncate(bytes.len() - 4);
    let slice = start_code_offsets(&bytes)
        .into_iter()
        .find(|&at| bytes[at + 3] == 1)
        .unwrap();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    decoder.push(&bytes, |_| {}).unwrap();
    assert!(decoder.release_intra_picture(|_| {}).unwrap());
    let mut continuation = bytes[slice..].to_vec();
    continuation.extend([0, 0, 1, 0xb7]);
    assert!(decoder.push(&continuation, |_| {}).is_err());
}
