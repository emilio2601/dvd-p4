//! Project-generated Core streams compared with independent `FFmpeg` PCM.
//! Regenerate or verify the oracle with `python3 tools/dts/pcm-oracle.py`.

use dvd_p4_dts::{CodedSubframe, CoreHeader, PredictionState, SubframeSideInfo, Synthesis};
use sha2::{Digest, Sha256};
use std::fmt::Write;

fn sha256(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

#[test]
#[allow(clippy::useless_conversion)] // Sample is f64 or f32, depending on the feature.
#[allow(clippy::large_stack_arrays, clippy::too_many_lines)] // Fixed Core workspaces and three direct cases.
fn generated_streams_match_independent_per_channel_pcm() {
    let reference = include_bytes!("../../../testdata/dts/pcm-oracle.f32le");
    assert_eq!(
        sha256(reference),
        "c05f427f0ed8b1c4c88e136476fce4af8eb3a9f243ca4962871e994f95a5a0d3"
    );
    let mut expected = reference
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&bytes| f64::from(f32::from_le_bytes(bytes)));
    // Both paths use the same independent samples. The f32 path has extra
    // rounding from its narrower coefficients and synthesis accumulation.
    let tolerance = if cfg!(feature = "f32-synthesis") {
        5e-6
    } else {
        4e-6
    };
    for (name, bytes, digest, channels, frame_count) in [
        (
            "stereo48",
            &include_bytes!("../../../testdata/dts/stereo48.dts")[..],
            "1d539157828622c6d762daa33f410892d98a7b581020e5b9150d98b27281fe22",
            2,
            24,
        ),
        (
            "surround51",
            &include_bytes!("../../../testdata/dts/surround51.dts")[..],
            "536d8812a5541acf4de49baab793976a8d00f3c0a29c98eed2bb981155fe09e0",
            6,
            24,
        ),
        (
            "asymmetric51",
            &include_bytes!("../../../testdata/dts/asymmetric51.dts")[..],
            "a171ab405eb34475a346223466142a720a180e8187405240bf42ff6de1777d10",
            6,
            8,
        ),
    ] {
        assert_eq!(sha256(bytes), digest, "{name}");
        let mut offset = 0;
        let mut sample_offset = 0;
        let mut synth = Synthesis::new();
        let mut prediction = PredictionState::new();
        while offset < bytes.len() {
            let header = CoreHeader::parse(&bytes[offset..]).unwrap();
            assert_eq!(header.frame.sample_rate_hz, 48_000);
            assert_eq!(
                header.frame.channel_arrangement,
                if channels == 2 { 2 } else { 9 }
            );
            assert_eq!(
                usize::from(header.primary_channels),
                if channels == 2 { 2 } else { 5 }
            );
            assert_eq!(header.lfe_interpolation, if channels == 2 { 0 } else { 2 });
            let frame = &bytes[offset..offset + header.frame.frame_len];
            let side = SubframeSideInfo::parse_first(frame, &header).unwrap();
            let coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
            assert!(coded.end_bit_offset <= frame.len() * 8);
            let mut subbands = [[[0.0; 32]; 32]; dvd_p4_dts::MAX_PRIMARY_CHANNELS];
            prediction.start_frame(header.predictor_history);
            coded
                .dequantize_with_history(&header, &side, &mut subbands, &mut prediction)
                .unwrap();
            let mut pcm = [0.0; 512 * 5];
            let samples = synth
                .synthesize(&header, side.subsubframes, &subbands, &mut pcm)
                .unwrap();
            assert_eq!(samples, 512);
            assert_eq!(header.frame.samples_per_channel, samples);
            assert!(pcm.iter().all(|value| value.is_finite()));
            let mut lfe = [0.0; 512];
            if channels == 6 {
                assert_eq!(
                    synth.synthesize_lfe(&header, &coded, &mut lfe).unwrap(),
                    samples
                );
                assert!(lfe.iter().all(|value| value.is_finite()));
            }
            for i in 0..samples {
                // Stride 31 visits every synthesis phase and crosses frame boundaries.
                if !(sample_offset + i).is_multiple_of(31) {
                    continue;
                }
                for channel in 0..channels {
                    // ETSI TS 102 114 V1.4.1 Table 5-4: Core C,L,R,SL,SR;
                    // FFmpeg's six-channel PCM order is L,R,C,LFE,SL,SR.
                    let value = if channels == 2 {
                        pcm[i * 2 + channel]
                    } else if channel == 3 {
                        lfe[i]
                    } else {
                        pcm[i * 5 + [1, 2, 0, 0, 3, 4][channel]]
                    };
                    // Match the fixed primary/LFE gain used by compare-pcm.sh;
                    // do not fit a gain to the decoder's output.
                    let gain = if channels == 6 && channel == 3 {
                        1.0
                    } else {
                        std::f64::consts::FRAC_1_SQRT_2
                    };
                    let actual = f64::from(value) / 32768.0 * gain;
                    let want = expected.next().expect("missing oracle sample");
                    assert!(
                        (actual - want).abs() <= tolerance,
                        "{name} sample {} channel {channel}: {actual} != {want}",
                        sample_offset + i
                    );
                }
            }
            sample_offset += samples;
            offset += header.frame.frame_len;
        }
        assert_eq!(sample_offset, frame_count * 512, "{name}");
    }
    assert!(expected.next().is_none(), "unused oracle samples");
}

#[test]
fn reused_coded_storage_matches_fresh_active_samples() {
    let stereo = &include_bytes!("../../../testdata/dts/stereo48.dts")[..];
    let surround = &include_bytes!("../../../testdata/dts/surround51.dts")[..];
    let mut reused = CodedSubframe::empty();
    for bytes in [surround, stereo, surround] {
        let header = CoreHeader::parse(bytes).unwrap();
        let frame = &bytes[..header.frame.frame_len];
        let side = SubframeSideInfo::parse_first(frame, &header).unwrap();
        let fresh = CodedSubframe::parse_first(frame, &header, &side).unwrap();
        reused.parse_into(frame, &header, &side).unwrap();
        assert_eq!(reused.end_bit_offset, fresh.end_bit_offset);
        assert_eq!(reused.lfe_samples, fresh.lfe_samples);
        assert_eq!(reused.lfe_sample_count, fresh.lfe_sample_count);
        assert_eq!(reused.lfe_scale_index, fresh.lfe_scale_index);
        for ch in 0..usize::from(header.primary_channels) {
            let channel = &header.channels[ch];
            for band in 0..usize::from(channel.high_frequency_vq_start) {
                let end = usize::from(side.subsubframes) * 8;
                assert_eq!(
                    reused.sample_indices[ch][band][..end],
                    fresh.sample_indices[ch][band][..end]
                );
            }
            for band in
                usize::from(channel.high_frequency_vq_start)..usize::from(channel.active_subbands)
            {
                assert_eq!(reused.vq_indices[ch][band], fresh.vq_indices[ch][band]);
            }
        }
    }
}
