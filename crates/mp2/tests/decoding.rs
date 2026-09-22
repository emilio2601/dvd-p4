//! Independent manual streams and binary-oracle PCM: testdata/mp2/manifest.json.
#![allow(clippy::float_cmp)]
use dvd_p4_mp2::{DecodeError, Decoder, FrameHeader, SAMPLES_PER_FRAME, Workspace};

fn fixture(name: &str, suffix: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../../testdata/mp2/{name}.{suffix}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn decode(input: &[u8]) -> Vec<f32> {
    let mut decoder = Decoder::new();
    let mut work = Workspace::default();
    let mut pcm = [0.0; 2304];
    let mut result = Vec::new();
    let mut offset = 0;
    while offset < input.len() {
        let info = decoder
            .decode_frame(&input[offset..], &mut pcm, &mut work)
            .unwrap_or_else(|e| panic!("at byte {offset}: {e:?}"));
        assert_eq!(
            info.samples_written,
            SAMPLES_PER_FRAME * info.header.mode.channels()
        );
        result.extend_from_slice(&pcm[..info.samples_written]);
        offset += info.bytes_consumed;
    }
    result
}

#[test]
fn matches_binary_oracle_for_all_tables_modes_and_quantizers() {
    for name in [
        "mono48",
        "stereo48",
        "stereo44",
        "mono32",
        "low48",
        "medium44",
        "silence",
        "quantizers",
        "joint",
        "joint32",
        "dual",
    ] {
        let input = fixture(name, "mp2");
        let channels = FrameHeader::parse(&input).unwrap().mode.channels();
        let actual = decode(&input);
        let reference: Vec<_> = fixture(name, "f32")
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes).clamp(-1.0, 1.0))
            .collect();
        assert_eq!(actual.len(), reference.len(), "{name}");
        for channel in 0..channels {
            let mut peak = 0.0_f64;
            let mut squared = 0.0;
            let mut count = 0_u32;
            for i in (channel..actual.len()).step_by(channels) {
                assert!(actual[i].is_finite() && (-1.0..=1.0).contains(&actual[i]));
                let error = f64::from(actual[i]) - f64::from(reference[i]);
                peak = peak.max(error.abs());
                squared += error * error;
                count += 1;
            }
            let rms = (squared / f64::from(count)).sqrt();
            eprintln!("{name} channel {channel}: rms={rms:e} peak={peak:e}");
            assert!(rms < 2e-6 && peak < 2e-5, "{name}: rms={rms} peak={peak}");
        }
    }
}

#[test]
fn truncation_output_capacity_reset_and_format_changes_are_transactional() {
    let input = fixture("stereo48", "mp2");
    let length = FrameHeader::parse(&input).unwrap().frame_len;
    let mut decoder = Decoder::new();
    let mut work = Workspace::default();
    let mut pcm = [0.25; 2305];
    for len in 0..length {
        assert!(
            decoder
                .decode_frame(&input[..len], &mut pcm, &mut work)
                .is_err()
        );
        assert_eq!(pcm, [0.25; 2305]);
    }
    let first = decoder.decode_frame(&input, &mut pcm, &mut work).unwrap();
    let expected = decode(&input);
    assert_eq!(&pcm[..2304], &expected[..2304]);
    assert_eq!(pcm[2304], 0.25);
    pcm.fill(0.25);
    assert_eq!(
        decoder.decode_frame(&input[length..], &mut pcm[..2303], &mut work),
        Err(DecodeError::OutputTooSmall {
            required: 2304,
            available: 2303
        })
    );
    for name in ["mono48", "stereo44"] {
        assert_eq!(
            decoder.decode_frame(&fixture(name, "mp2"), &mut pcm, &mut work),
            Err(DecodeError::FormatChanged)
        );
        assert_eq!(pcm, [0.25; 2305]);
    }
    decoder
        .decode_frame(&input[first.bytes_consumed..], &mut pcm, &mut work)
        .unwrap();
    assert_eq!(&pcm[..2304], &expected[2304..4608]);
    decoder.reset();
    decoder.decode_frame(&input, &mut pcm, &mut work).unwrap();
    assert_eq!(&pcm[..2304], &expected[..2304]);
}

#[test]
fn crc_failure_and_late_invalid_group_preserve_history_and_pcm() {
    let input = fixture("quantizers", "mp2");
    let mut decoder = Decoder::new();
    let mut work = Workspace::default();
    let mut pcm = [0.5; 2304];
    decoder.decode_frame(&input, &mut pcm, &mut work).unwrap();
    pcm.fill(0.5);
    let mut bad_crc = input[576..1152].to_vec();
    bad_crc[6] ^= 0x80;
    assert!(matches!(
        decoder.decode_frame(&bad_crc, &mut pcm, &mut work),
        Err(DecodeError::CrcMismatch { .. })
    ));
    assert_eq!(pcm, [0.5; 2304]);
    // Manual first frame: header+CRC 48 bits, allocation 88, selection 2,
    // scale factors 18, then twelve 5-bit grouped codewords. Break the last
    // codeword (31 exceeds 3^3). Sample bits are outside CRC coverage.
    let mut late = input[..576].to_vec();
    for bit in 211..216 {
        late[bit / 8] |= 1 << (7 - bit % 8);
    }
    assert!(matches!(
        decoder.decode_frame(&late, &mut pcm, &mut work),
        Err(DecodeError::InvalidSyntax {
            field: "grouped quantizer code",
            ..
        })
    ));
    assert_eq!(pcm, [0.5; 2304]);
    decoder
        .decode_frame(&input[576..], &mut pcm, &mut work)
        .unwrap();
    assert_eq!(&pcm[..1152], &decode(&input)[1152..2304]);
}

#[test]
fn bounded_mutations_do_not_panic_or_publish_failed_frames() {
    let original = fixture("stereo48", "mp2");
    let length = FrameHeader::parse(&original).unwrap().frame_len;
    let mut decoder = Decoder::new();
    let mut work = Workspace::default();
    let mut pcm = [0.25; 2304];
    for offset in (0..length).step_by(7) {
        for mask in [1, 0x55, 0xff] {
            let mut input = original[..length].to_vec();
            input[offset] ^= mask;
            decoder.reset();
            pcm.fill(0.25);
            match decoder.decode_frame(&input, &mut pcm, &mut work) {
                Ok(info) => assert!(pcm[..info.samples_written].iter().all(|x| x.is_finite())),
                Err(_) => assert_eq!(pcm, [0.25; 2304]),
            }
        }
    }
}

#[test]
fn storage_is_bounded() {
    assert!(core::mem::size_of::<Decoder>() < 9 * 1024);
    assert!(core::mem::size_of::<Workspace>() < 10 * 1024);
}

#[test]
fn invalid_scale_and_ungrouped_samples_are_rejected() {
    let input = fixture("quantizers", "mp2");
    let mut decoder = Decoder::new();
    let mut work = Workspace::default();
    let mut pcm = [0.25; 2304];
    // In the manually written mono frame, the first scale starts at bit 138.
    let mut bad_scale = input[..576].to_vec();
    for bit in 138..144 {
        bad_scale[bit / 8] |= 1 << (7 - bit % 8);
    }
    assert_eq!(
        decoder.decode_frame(&bad_scale, &mut pcm, &mut work),
        Err(DecodeError::InvalidSyntax {
            bit: 138,
            field: "reserved scale factor"
        })
    );
    assert_eq!(pcm, [0.25; 2304]);
    // The third manual frame uses seven levels, one scale (6 bits), and
    // individual 3-bit samples. Code 7 is outside its quantizer range.
    let mut bad_code = input[1152..1728].to_vec();
    for bit in 144..147 {
        bad_code[bit / 8] |= 1 << (7 - bit % 8);
    }
    assert_eq!(
        decoder.decode_frame(&bad_code, &mut pcm, &mut work),
        Err(DecodeError::InvalidSyntax {
            bit: 144,
            field: "quantizer code"
        })
    );
    assert_eq!(pcm, [0.25; 2304]);
}

#[test]
fn crc_protects_header_and_selection_but_not_ancillary_data() {
    let input = fixture("quantizers", "mp2");
    for (byte, mask) in [(3, 4), (17, 0x40)] {
        let mut corrupt = input[..576].to_vec();
        corrupt[byte] ^= mask;
        assert!(matches!(
            Decoder::new().decode_frame(&corrupt, &mut [0.0; 2304], &mut Workspace::default()),
            Err(DecodeError::CrcMismatch { .. })
        ));
    }
    let mut ancillary = input[..576].to_vec();
    ancillary[575] = 0xff;
    assert_eq!(decode(&ancillary), decode(&input[..576]));
}

#[test]
fn low_rate_joint_boundary_is_clamped_and_bitrate_changes_keep_history() {
    // Zero allocation in the eight-band low-rate table. The advertised
    // joint boundary is 16, so it must clamp to the eight coded subbands.
    let mut silent = [0_u8; 192];
    silent[..4].copy_from_slice(&[0xff, 0xfd, 0x44, 0x70]);
    assert_eq!(decode(&silent), vec![0.0; 2304]);
    // Compare decoding a changed-rate silent frame with equivalent silence
    // at the original rate. Both must drain identical prior filter history.
    let original = fixture("stereo48", "mp2");
    let mut continued = original[..576].to_vec();
    continued.extend_from_slice(&silent);
    let changed = decode(&continued);
    let mut same_rate = [0_u8; 576];
    same_rate[..4].copy_from_slice(&[0xff, 0xfd, 0xa4, 0]);
    continued.truncate(576);
    continued.extend_from_slice(&same_rate);
    assert_eq!(changed, decode(&continued));
    assert!(changed[2304..].iter().any(|&sample| sample != 0.0));
}
