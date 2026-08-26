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
}

const FIXTURES: &[OracleFixture] = &[
    OracleFixture {
        path: "../../testdata/generated/streams/progressive-p-32x32-motion.hex",
        width: 32,
        height: 32,
        frames: 2,
        visible_samples: 3_072,
        decoded_sha256: "0b36c235cb5a1069b8e78bea1e03e517ea9fe703deb048b293f30e820e179fc3",
    },
    OracleFixture {
        path: "../../testdata/generated/streams/progressive-p-64x32-ipp.hex",
        width: 64,
        height: 32,
        frames: 3,
        visible_samples: 9_216,
        decoded_sha256: "6090237d4d74c4285ae165f2b290ecd5383831239ec4258d4863680c3e00fd75",
    },
    OracleFixture {
        path: "../../testdata/generated/streams/intra-720x480-ntsc.m2v",
        width: 720,
        height: 480,
        frames: 3,
        visible_samples: 1_555_200,
        decoded_sha256: "f7216245045ebe5684525aa380373bff5388bc9e54816d1faefd3d3d78b90dbc",
    },
    OracleFixture {
        path: "../../testdata/generated/streams/intra-720x576-pal.m2v",
        width: 720,
        height: 576,
        frames: 3,
        visible_samples: 1_866_240,
        decoded_sha256: "7142e8847ac59ecdba23cba100cb1fe7ba77e1a9602a4734b27d8f5633da9d23",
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
