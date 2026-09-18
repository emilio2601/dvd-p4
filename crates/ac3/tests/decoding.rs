//! Project-owned streams and recorded binary-oracle PCM. No fixture imports
//! production tables or encoding helpers. See testdata/ac3/*manifest.json.
#![allow(clippy::float_cmp)] // Exact sentinel and deterministic reset checks.
mod support;
use dvd_p4_ac3::{DecodeError, Decoder, FrameHeader, MAX_CHANNELS, SAMPLES_PER_FRAME, Workspace};
use support::repair_crc;

fn fixture(name: &str, extension: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../../testdata/ac3/{name}.{extension}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}
fn decode(input: &[u8]) -> Vec<f32> {
    let mut decoder = Decoder::new();
    let mut work = Workspace::default();
    let mut pcm = vec![0.0; MAX_CHANNELS * SAMPLES_PER_FRAME];
    let mut offset = 0;
    let mut result = Vec::new();
    while offset < input.len() {
        let frame = decoder
            .decode_frame(&input[offset..], &mut pcm, &mut work)
            .unwrap();
        assert_eq!(
            frame.samples_written,
            SAMPLES_PER_FRAME * frame.format.channels()
        );
        result.extend_from_slice(&pcm[..frame.samples_written]);
        offset += frame.bytes_consumed;
    }
    result
}

#[test]
fn matches_independent_oracle_on_each_channel() {
    // Dither is deliberately independent from the oracle (6.3.4). Noise-rich
    // low-bitrate streams require statistical limits. Manual no-dither streams
    // have a tight bound for transform and coupling arithmetic.
    for (name, channels, rms_limit, peak_limit) in [
        ("mono48", 1, 2e-6, 2e-5),
        ("mono32", 1, 2e-6, 2e-5),
        ("stereo44", 2, 8e-5, 9e-4),
        ("stereo48", 2, 0.007, 0.03),
        ("surround51", 6, 0.008, 0.04),
        ("silence", 2, 2e-6, 1e-5),
        ("switching", 1, 2e-9, 2e-8),
        ("coupled", 2, 3e-9, 2e-8),
    ] {
        let actual = decode(&fixture(name, "ac3"));
        let bytes = fixture(name, "f32");
        let reference: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| f32::from_le_bytes(*word))
            .collect();
        assert_eq!(actual.len(), reference.len(), "{name}");
        assert!(
            actual
                .iter()
                .all(|x| x.is_finite() && (-1.0..=1.0).contains(x))
        );
        for channel in 0..channels {
            let mut squared = 0.0;
            let mut peak = 0.0_f64;
            let mut count = 0_u32;
            for index in (channel..actual.len()).step_by(channels) {
                let error = f64::from(actual[index]) - f64::from(reference[index]);
                squared += error * error;
                peak = peak.max(error.abs());
                count += 1;
            }
            let rms = (squared / f64::from(count)).sqrt();
            assert!(
                rms < rms_limit && peak < peak_limit,
                "{name} channel {channel}: rms={rms}, peak={peak}"
            );
        }
    }
}

#[test]
fn validates_both_crc_regions() {
    let original = fixture("mono48", "ac3");
    let length = FrameHeader::parse(&original).unwrap().frame_len;
    let mut decoder = Decoder::new();
    let mut workspace = Workspace::default();
    let mut pcm = vec![0.125; 9216];
    for (offset, section) in [(20, 1), (length - 3, 2)] {
        let mut input = original.clone();
        input[offset] ^= 1;
        assert_eq!(
            decoder.decode_frame(&input, &mut pcm, &mut workspace),
            Err(DecodeError::CrcMismatch { section })
        );
        assert!(pcm.iter().all(|&sample| sample == 0.125));
    }
    assert!(
        decoder
            .decode_frame(&original, &mut pcm, &mut workspace)
            .is_ok()
    );
}

#[test]
fn failed_calls_preserve_output_overlap_and_dither() {
    let input = fixture("stereo48", "ac3");
    let mut decoder = Decoder::new();
    let mut workspace = Workspace::default();
    let mut pcm = vec![0.25; 9217];
    let first = decoder
        .decode_frame(&input, &mut pcm, &mut workspace)
        .unwrap();
    assert_eq!(pcm[9216], 0.25);
    let rest = &input[first.bytes_consumed..];
    pcm.fill(0.25);
    assert_eq!(
        decoder.decode_frame(rest, &mut pcm[..3071], &mut workspace),
        Err(DecodeError::OutputTooSmall {
            required: 3072,
            available: 3071
        })
    );
    assert!(pcm.iter().all(|&sample| sample == 0.25));
    let second = decoder
        .decode_frame(rest, &mut pcm, &mut workspace)
        .unwrap();
    let all = decode(&input);
    assert_eq!(&pcm[..second.samples_written], &all[3072..6144]);
    decoder.reset();
    decoder
        .decode_frame(&input, &mut pcm, &mut workspace)
        .unwrap();
    assert_eq!(&pcm[..3072], &all[..3072]);
}

#[test]
fn rejects_format_changes_until_reset() {
    let mut decoder = Decoder::new();
    let mut workspace = Workspace::default();
    let mut pcm = vec![0.0; 9216];
    decoder
        .decode_frame(&fixture("mono48", "ac3"), &mut pcm, &mut workspace)
        .unwrap();
    let old = pcm.clone();
    for name in ["mono32", "stereo48", "surround51"] {
        assert_eq!(
            decoder.decode_frame(&fixture(name, "ac3"), &mut pcm, &mut workspace),
            Err(DecodeError::FormatChanged)
        );
        assert_eq!(pcm, old);
    }
    decoder.reset();
    assert!(
        decoder
            .decode_frame(&fixture("surround51", "ac3"), &mut pcm, &mut workspace)
            .is_ok()
    );
}

#[test]
fn every_partial_frame_is_rejected_without_output() {
    let input = fixture("switching", "ac3");
    let mut decoder = Decoder::new();
    let mut workspace = Workspace::default();
    let mut pcm = [0.5; 1536];
    for length in 0..1536 {
        assert!(
            decoder
                .decode_frame(&input[..length], &mut pcm, &mut workspace)
                .is_err()
        );
        assert_eq!(pcm, [0.5; 1536]);
    }
}

#[test]
fn malformed_later_block_is_transactional() {
    let original = fixture("switching", "ac3");
    let mut corrupt = original[..1536].to_vec();
    // The independent writer places block 1 at bit 1448. Enable coupling in
    // mono in that block, after a valid block has reached synthesis.
    for bit in [1451, 1452] {
        corrupt[bit / 8] |= 1 << (7 - bit % 8);
    }
    repair_crc(&mut corrupt);
    let mut decoder = Decoder::new();
    let mut workspace = Workspace::default();
    let mut pcm = [0.5; 1536];
    assert!(matches!(
        decoder.decode_frame(&corrupt, &mut pcm, &mut workspace),
        Err(DecodeError::InvalidSyntax {
            field: "coupling in mono or dual mono",
            ..
        })
    ));
    assert_eq!(pcm, [0.5; 1536]);
    decoder
        .decode_frame(&original, &mut pcm, &mut workspace)
        .unwrap();
    assert_eq!(&pcm[..], &decode(&original)[..1536]);
}

#[test]
fn crc_valid_mutations_do_not_panic_or_publish_partial_output() {
    let original = fixture("coupled", "ac3");
    let mut decoder = Decoder::new();
    let mut workspace = Workspace::default();
    let mut pcm = vec![0.5; 9216];
    // Header and side information mutations get past CRC checks and reach the
    // parser's bounded loops. Successful mutations must produce finite PCM.
    for offset in (4..160).step_by(3) {
        let mut input = original.clone();
        input[offset] ^= 0xa5;
        repair_crc(&mut input);
        decoder.reset();
        pcm.fill(0.5);
        match decoder.decode_frame(&input, &mut pcm, &mut workspace) {
            Ok(result) => assert!(pcm[..result.samples_written].iter().all(|x| x.is_finite())),
            Err(_) => assert!(pcm.iter().all(|&x| x == 0.5)),
        }
    }
}
