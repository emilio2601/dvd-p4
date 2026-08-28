mod support;

use core::convert::Infallible;

use dvd_p4_mpeg2::{
    ChromaFormat, DecodeLimits, FrameLayout, FrameStore, Mpeg2Decoder, VideoEvent,
    VisibleFrameHash, VisibleFrameHashError, hash_visible_frame,
};
use support::PullDecoderTestExt;

const GRAY_16_HEX: &str = include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex");
const PICTURE_QUANTIZATION_16_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-16x16-picture-quantization.hex");
const MULTISLICE_32_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-32x32-multislice.hex");
const PADDED_18_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-18x18-padded.hex");
const EXPECTED_HASHES: &str = include_str!("../../../testdata/expected/intra-visible.sha256");

#[derive(Clone, Copy, Debug)]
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

fn fixture_bytes(hex: &str) -> Vec<u8> {
    hex.split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture contains valid hexadecimal"))
        .collect()
}

fn expected_sha256(name: &str) -> [u8; 32] {
    let hex = EXPECTED_HASHES
        .lines()
        .find_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            (fields.next() == Some(name)).then(|| fields.next().expect("hash field is present"))
        })
        .expect("fixture has an expected visible hash");
    let mut digest = [0_u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16)
            .expect("expected digest is hexadecimal");
    }
    digest
}

fn decode_owned(chunks: &[&[u8]]) -> (FrameLayout, Vec<u8>, VisibleFrameHash) {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    let mut output = None;
    for chunk in chunks {
        decoder
            .push(chunk, |event| {
                if let VideoEvent::Frame(picture) = event {
                    let hash = hash_visible_frame(picture.layout, picture.frame.as_ref())
                        .expect("decoder-provided frame matches its layout");
                    output = Some((picture.layout, picture.frame, hash));
                }
            })
            .expect("fixture chunk is valid");
    }
    decoder
        .finish(|event| {
            if let VideoEvent::Frame(picture) = event {
                let hash = hash_visible_frame(picture.layout, picture.frame.as_ref())
                    .expect("decoder-provided frame matches its layout");
                output = Some((picture.layout, picture.frame, hash));
            }
        })
        .expect("fixture stream is complete");
    output.expect("fixture emits one completed frame")
}

#[test]
fn matches_independent_visible_hashes_in_plane_major_row_order() {
    for (name, fixture, dimensions) in [
        ("intra-16x16-gray", GRAY_16_HEX, (16, 16)),
        (
            "intra-16x16-picture-quantization",
            PICTURE_QUANTIZATION_16_HEX,
            (16, 16),
        ),
        ("intra-32x32-multislice", MULTISLICE_32_HEX, (32, 32)),
        ("intra-18x18-padded", PADDED_18_HEX, (18, 18)),
    ] {
        let bytes = fixture_bytes(fixture);
        let (layout, _, hash) = decode_owned(&[&bytes]);

        assert_eq!((layout.visible_width, layout.visible_height), dimensions);
        assert_eq!((hash.visible_width, hash.visible_height), dimensions);
        assert_eq!(hash.chroma_format, ChromaFormat::Chroma420);
        assert_eq!(hash.bit_depth, 8);
        assert_eq!(hash.sha256, expected_sha256(name), "fixture {name}");
    }
}

#[test]
fn excludes_reconstructed_right_and_bottom_coded_padding() {
    let bytes = fixture_bytes(PADDED_18_HEX);
    let (layout, mut frame, expected) = decode_owned(&[&bytes]);
    assert_eq!(
        (
            layout.visible_width,
            layout.visible_height,
            layout.coded_width,
            layout.coded_height,
        ),
        (18, 18, 32, 32)
    );

    let mut changed = 0_usize;
    changed += overwrite_padding(
        &mut frame,
        0,
        layout.y_stride,
        usize::from(layout.coded_height),
        usize::from(layout.visible_width),
        usize::from(layout.visible_height),
    );
    let coded_chroma_height = usize::from(layout.coded_height) / 2;
    changed += overwrite_padding(
        &mut frame,
        layout.cb_offset,
        layout.chroma_stride,
        coded_chroma_height,
        usize::from(layout.visible_chroma_width()),
        usize::from(layout.visible_chroma_height()),
    );
    changed += overwrite_padding(
        &mut frame,
        layout.cr_offset,
        layout.chroma_stride,
        coded_chroma_height,
        usize::from(layout.visible_chroma_width()),
        usize::from(layout.visible_chroma_height()),
    );
    assert_eq!(changed, layout.allocation_len() - (18 * 18 + 2 * 9 * 9));

    assert_eq!(
        hash_visible_frame(layout, &frame).expect("mutated frame remains complete"),
        expected
    );

    frame[0] ^= 0xff;
    assert_ne!(
        hash_visible_frame(layout, &frame)
            .expect("visible mutation remains structurally valid")
            .sha256,
        expected.sha256
    );
}

#[test]
fn combined_decode_and_hash_is_invariant_at_every_chunk_boundary() {
    let bytes = fixture_bytes(PADDED_18_HEX);
    let (_, _, expected) = decode_owned(&[&bytes]);

    for split in 0..=bytes.len() {
        let (_, _, actual) = decode_owned(&[&bytes[..split], &bytes[split..]]);
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    let (_, _, actual) = decode_owned(&byte_chunks);
    assert_eq!(actual, expected);
}

#[test]
fn rejects_short_storage_before_hashing() {
    let bytes = fixture_bytes(PADDED_18_HEX);
    let (layout, frame, _) = decode_owned(&[&bytes]);

    assert_eq!(
        hash_visible_frame(layout, &frame[..frame.len() - 1]),
        Err(VisibleFrameHashError {
            required: 1_536,
            actual: 1_535,
        })
    );
}

fn overwrite_padding(
    frame: &mut [u8],
    offset: usize,
    stride: usize,
    coded_height: usize,
    visible_width: usize,
    visible_height: usize,
) -> usize {
    let mut changed = 0;
    for row in 0..coded_height {
        let row_start = offset + row * stride;
        let first_padding_column = if row < visible_height {
            visible_width
        } else {
            0
        };
        for sample in &mut frame[row_start + first_padding_column..row_start + stride] {
            *sample ^= 0x5a;
            changed += 1;
        }
    }
    changed
}
