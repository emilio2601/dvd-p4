//! Project-generated streams verify complete Core sample-array bit alignment.

use dvd_p4_dts::{CodedSubframe, CoreHeader, Sample, SubframeSideInfo, Synthesis};

#[test]
#[allow(clippy::large_stack_arrays)] // The scalar Core workspaces are fixed-size arrays.
fn generated_stereo_and_surround_frames_reach_subframe_sync() {
    for (bytes, arrangement, frame_len, channels, lfe) in [
        (
            &include_bytes!("../../../testdata/dts/stereo48.dts")[..],
            2,
            1024,
            2,
            0,
        ),
        (
            &include_bytes!("../../../testdata/dts/surround51.dts")[..],
            9,
            2048,
            5,
            2,
        ),
    ] {
        let mut offset = 0;
        let mut frames = 0;
        let mut nonzero = false;
        let mut synth = Synthesis::new();
        let mut square_sum = 0.0;
        let mut peak = 0.0 as Sample;
        while offset < bytes.len() {
            let header = CoreHeader::parse(&bytes[offset..]).unwrap();
            assert_eq!(header.frame.sample_rate_hz, 48_000);
            assert_eq!(header.frame.channel_arrangement, arrangement);
            assert_eq!(header.frame.frame_len, frame_len);
            assert_eq!(header.primary_channels, channels);
            assert_eq!(header.lfe_interpolation, lfe);
            let frame = &bytes[offset..offset + header.frame.frame_len];
            let side = SubframeSideInfo::parse_first(frame, &header).unwrap();
            assert_eq!(side.subsubframes, 2);
            let coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
            let mut subbands = [[[0.0; 32]; 32]; dvd_p4_dts::MAX_PRIMARY_CHANNELS];
            coded.dequantize(&header, &side, &mut subbands).unwrap();
            assert!(
                subbands
                    .iter()
                    .flatten()
                    .flatten()
                    .all(|value| value.is_finite())
            );
            let mut pcm = [0.0; 512 * 5];
            let samples = synth
                .synthesize(&header, side.subsubframes, &subbands, &mut pcm)
                .unwrap();
            assert_eq!(samples, header.frame.samples_per_channel);
            if header.lfe_interpolation != 0 {
                let mut lfe = [0.0; 512];
                assert_eq!(
                    synth.synthesize_lfe(&header, &coded, &mut lfe).unwrap(),
                    samples
                );
                assert!(lfe.iter().all(|value| value.is_finite()));
            }
            for &value in &pcm[..samples * usize::from(header.primary_channels)] {
                square_sum += value * value;
                peak = peak.max(value.abs());
            }
            nonzero |= coded
                .sample_indices
                .iter()
                .flat_map(|channel| channel.iter().flatten())
                .any(|&index| index != 0);
            assert!(coded.end_bit_offset <= frame.len() * 8);
            offset += header.frame.frame_len;
            frames += 1;
        }
        assert_eq!(frames, 24);
        assert!(nonzero);
        assert!(square_sum > 0.0);
        assert!(peak > 1000.0);
    }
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
