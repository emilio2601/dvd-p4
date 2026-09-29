//! Project-generated streams verify complete Core sample-array bit alignment.

use dvd_p4_dts::{CodedSubframe, CoreHeader, Sample, SubframeSideInfo, Synthesis};

#[test]
#[allow(clippy::large_stack_arrays)] // The scalar Core workspaces are fixed-size arrays.
fn generated_stereo_and_surround_frames_reach_subframe_sync() {
    for bytes in [
        &include_bytes!("../../../testdata/dts/stereo48.dts")[..],
        &include_bytes!("../../../testdata/dts/surround51.dts")[..],
    ] {
        let mut offset = 0;
        let mut frames = 0;
        let mut nonzero = false;
        let mut synth = Synthesis::new();
        let mut square_sum = 0.0;
        let mut peak = 0.0 as Sample;
        while offset < bytes.len() {
            let header = CoreHeader::parse(&bytes[offset..]).unwrap();
            let frame = &bytes[offset..offset + header.frame.frame_len];
            let side = SubframeSideInfo::parse_first(frame, &header).unwrap();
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
        assert!(frames > 10);
        assert!(nonzero);
        assert!(square_sum > 0.0);
        assert!(peak > 1000.0);
    }
}
