use std::{fmt::Write as _, fs};

use dvd_p4_host::{decode_m2v_bytes, write_visible_frame};
use sha2::{Digest, Sha256};

struct OracleFixture {
    path: &'static str,
    width: u16,
    height: u16,
    frames: u64,
    visible_samples: u64,
    decoded_sha256: &'static str,
    final_frame_sha256: Option<&'static str>,
}

const FIXTURES: &[OracleFixture] = &[
    OracleFixture {
        path: "../../testdata/generated/streams/progressive-p-16x16-sequence-matrix-chroma.hex",
        width: 16,
        height: 16,
        frames: 4,
        visible_samples: 1_536,
        decoded_sha256: "e1e65584b94e849deae3d5f386a172b75c4b258e3fa569555fb044edfc6bea90",
        final_frame_sha256: Some(
            "c370790fdc5e1252f3d193a8bb63a0f525155196fcabe62258dcf6e82820c75f",
        ),
    },
    OracleFixture {
        path: "../../testdata/generated/streams/progressive-p-16x16-matrix-intra.hex",
        width: 16,
        height: 16,
        frames: 3,
        visible_samples: 1_152,
        decoded_sha256: "9894be6358343a589d35642496af2917faaca5d5ad0772982d238ada459ec99f",
        final_frame_sha256: Some(
            "89fc5a6ddbfcffde775eadaf84391669c6be58c18c60ae92cb2e8b2e4cf26917",
        ),
    },
    OracleFixture {
        path: "../../testdata/generated/streams/progressive-p-32x32-fcode2.hex",
        width: 32,
        height: 32,
        frames: 2,
        visible_samples: 3_072,
        decoded_sha256: "9c59f1e07bcd32a7e764e374a31acda4a17f4e1bf07c075b5e748ef9da46649f",
        final_frame_sha256: Some(
            "fa2b72fabf7787216f780860aed68fe52d209a99f177e935fb7d6d2fefc0e21b",
        ),
    },
    OracleFixture {
        path: "../../testdata/generated/streams/progressive-p-32x32-motion.hex",
        width: 32,
        height: 32,
        frames: 2,
        visible_samples: 3_072,
        decoded_sha256: "0b36c235cb5a1069b8e78bea1e03e517ea9fe703deb048b293f30e820e179fc3",
        final_frame_sha256: Some(
            "6179a3b3fd67e322e87f2b5ab9b7b6d498b50b7984f7f815bf08be737f72800f",
        ),
    },
    OracleFixture {
        path: "../../testdata/generated/streams/progressive-p-64x32-ipp.hex",
        width: 64,
        height: 32,
        frames: 3,
        visible_samples: 9_216,
        decoded_sha256: "6090237d4d74c4285ae165f2b290ecd5383831239ec4258d4863680c3e00fd75",
        final_frame_sha256: None,
    },
    OracleFixture {
        path: "../../testdata/generated/streams/intra-720x480-ntsc.m2v",
        width: 720,
        height: 480,
        frames: 3,
        visible_samples: 1_555_200,
        decoded_sha256: "f7216245045ebe5684525aa380373bff5388bc9e54816d1faefd3d3d78b90dbc",
        final_frame_sha256: None,
    },
    OracleFixture {
        path: "../../testdata/generated/streams/intra-720x576-pal.m2v",
        width: 720,
        height: 576,
        frames: 3,
        visible_samples: 1_866_240,
        decoded_sha256: "7142e8847ac59ecdba23cba100cb1fe7ba77e1a9602a4734b27d8f5633da9d23",
        final_frame_sha256: None,
    },
];

#[test]
fn oracle_vectors_are_chunk_invariant() {
    for fixture in FIXTURES {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture.path);
        let bytes = read_fixture(&path);

        for chunk_bytes in [1, 4_096, bytes.len()] {
            let mut output = Vec::with_capacity(
                usize::try_from(fixture.visible_samples).expect("fixture output fits usize"),
            );
            let mut observed_dimensions = None;
            let report = decode_m2v_bytes(&bytes, chunk_bytes, |picture| {
                let dimensions = (picture.layout.visible_width, picture.layout.visible_height);
                if let Some(previous) = observed_dimensions {
                    assert_eq!(dimensions, previous);
                } else {
                    observed_dimensions = Some(dimensions);
                }
                write_visible_frame(&mut output, picture.layout, picture.frame.as_ref())
            })
            .unwrap_or_else(|error| panic!("decode {}: {error}", path.display()));

            assert_eq!(report.frames, fixture.frames);
            assert_eq!(report.visible_samples, fixture.visible_samples);
            assert_eq!(observed_dimensions, Some((fixture.width, fixture.height)));
            assert_eq!(sha256_hex(&output), fixture.decoded_sha256);
            if let Some(expected) = fixture.final_frame_sha256 {
                let frame_samples = usize::try_from(fixture.visible_samples / fixture.frames)
                    .expect("fixture frame size fits usize");
                let frames = usize::try_from(fixture.frames).expect("fixture count fits usize");
                assert_eq!(output.len(), frame_samples * frames);
                assert_eq!(
                    sha256_hex(&output[output.len() - frame_samples..]),
                    expected
                );
            }
        }
    }
}

fn read_fixture(path: &std::path::Path) -> Vec<u8> {
    if path.extension().is_some_and(|extension| extension == "hex") {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read oracle fixture {}: {error}", path.display()));
        text.split_ascii_whitespace()
            .map(|byte| {
                u8::from_str_radix(byte, 16)
                    .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
            })
            .collect()
    } else {
        fs::read(path)
            .unwrap_or_else(|error| panic!("read oracle fixture {}: {error}", path.display()))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            write!(output, "{byte:02x}").expect("writing to a string cannot fail");
            output
        })
}
