//! Complete generated streams exercise the scalar and fused coefficient paths.
//! Run this test with and without `--features fused-coefficients`.
#![cfg(feature = "visible-hash")]

mod support;

use std::{convert::Infallible, fmt::Write, fs, path::Path};

use dvd_p4_mpeg2::{DecodeLimits, FrameLayout, FrameStore, Mpeg2Decoder, VideoEvent};
use sha2::{Digest, Sha256};
use support::PullDecoderTestExt;

#[derive(Clone, Copy)]
struct VecStore;

impl FrameStore for VecStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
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
        frame
    }
}

fn visible_rows(hasher: &mut Sha256, frame: &[u8], layout: FrameLayout) {
    let planes = [
        (
            0,
            layout.y_stride,
            usize::from(layout.visible_width),
            usize::from(layout.visible_height),
        ),
        (
            layout.cb_offset,
            layout.chroma_stride,
            usize::from(layout.visible_chroma_width()),
            usize::from(layout.visible_chroma_height()),
        ),
        (
            layout.cr_offset,
            layout.chroma_stride,
            usize::from(layout.visible_chroma_width()),
            usize::from(layout.visible_chroma_height()),
        ),
    ];
    for (offset, stride, width, height) in planes {
        for row in 0..height {
            let start = offset + row * stride;
            hasher.update(&frame[start..start + width]);
        }
    }
}

fn manifest_value<'a>(manifest: &'a str, key: &str) -> &'a str {
    manifest
        .lines()
        .find_map(|line| {
            line.strip_prefix(key)
                .and_then(|value| value.strip_prefix('='))
        })
        .unwrap_or_else(|| panic!("fixture manifest lacks {key}"))
}

#[test]
fn complete_i_p_b_streams_match_checked_manifest_output() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // I slices cover alternate VLC. The three P fixtures cover residuals,
    // motion, and a sequence matrix. The B fixture checks anchor reordering.
    for name in [
        "intra-32x32-alternate-vlc",
        "progressive-p-64x32-ipp",
        "progressive-p-16x16-sequence-matrix-chroma",
        "progressive-b-16x16-ibbp",
    ] {
        let manifest = fs::read_to_string(root.join(format!("testdata/manifests/{name}.txt")))
            .expect("fixture manifest is present");
        let path = root.join(manifest_value(&manifest, "stream_path"));
        let bytes = if path.extension().is_some_and(|extension| extension == "hex") {
            fs::read_to_string(path)
                .expect("hex fixture is present")
                .split_ascii_whitespace()
                .map(|byte| u8::from_str_radix(byte, 16).expect("fixture byte is hexadecimal"))
                .collect::<Vec<_>>()
        } else {
            fs::read(path).expect("binary fixture is present")
        };
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
        let mut digest = Sha256::new();
        let mut frames = 0_usize;
        let mut observe = |event: VideoEvent<Vec<u8>>| {
            if let VideoEvent::Frame(picture) = event {
                visible_rows(&mut digest, picture.frame.as_ref(), picture.layout);
                frames += 1;
            }
        };
        decoder.push(&bytes, &mut observe).expect("valid fixture");
        decoder.finish(&mut observe).expect("complete fixture");
        assert_eq!(
            frames.to_string(),
            manifest_value(&manifest, "frame_count"),
            "{name} frame count"
        );
        let actual = digest.finalize();
        let mut actual_hex = String::with_capacity(actual.len() * 2);
        for byte in actual {
            write!(&mut actual_hex, "{byte:02x}").expect("write to a string");
        }
        assert_eq!(
            actual_hex,
            manifest_value(&manifest, "decoder_output_sha256"),
            "{name} reconstructed visible frames"
        );
    }
}
