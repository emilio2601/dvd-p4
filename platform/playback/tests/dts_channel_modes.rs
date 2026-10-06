//! Project-generated DTS Core frames cover every Table 5-4 channel mode.

use dvd_p4_dts::CoreHeader;
use dvd_p4_dvd_ifo::{AudioCodec, AudioStream};
use dvd_p4_playback::audio::Audio;

const PRIMARY_COUNTS: [u8; 16] = [1, 2, 2, 2, 2, 3, 3, 4, 4, 5, 6, 6, 6, 7, 8, 8];
const FRAMES: &[u8] = include_bytes!("../../../testdata/dts/channel-modes.dts");
const IMPULSES: &[u8] = include_bytes!("../../../testdata/dts/channel-impulses.dts");

// Six-channel output bits: left, right, center, LFE, surround left, surround right.
// Input labels follow ETSI TS 102 114 V1.4.1, Table 5-4.
fn expected_routes(mode: usize) -> &'static [u8] {
    match mode {
        0 => &[4],
        1 | 2 | 4 => &[1, 2],
        3 => &[3, 3],
        5 => &[4, 1, 2],
        6 => &[1, 2, 48],
        7 => &[4, 1, 2, 48],
        8 => &[1, 2, 16, 32],
        9 => &[4, 1, 2, 16, 32],
        10 => &[5, 6, 1, 2, 16, 32],
        11 => &[4, 1, 2, 16, 32, 4],
        12 => &[4, 48, 1, 2, 16, 32],
        13 => &[5, 4, 6, 1, 2, 16, 32],
        14 => &[5, 6, 1, 2, 16, 16, 32, 32],
        15 => &[5, 4, 6, 1, 2, 16, 48, 32],
        _ => unreachable!(),
    }
}

#[test]
fn every_core_arrangement_reaches_stereo_and_six_channel_pcm() {
    assert_eq!(FRAMES.len(), 16 * 96);
    for (mode, &channels) in PRIMARY_COUNTS.iter().enumerate() {
        let frame = &FRAMES[mode * 96..(mode + 1) * 96];
        let header =
            CoreHeader::parse(frame).unwrap_or_else(|error| panic!("mode {mode}: {error:?}"));
        assert_eq!(
            header.frame.channel_arrangement,
            u8::try_from(mode).unwrap()
        );
        assert_eq!(header.primary_channels, channels);
        for output_channels in [2, 6] {
            let mut packet = Vec::with_capacity(4 + frame.len());
            packet.extend_from_slice(&[0x88, 1, 0, 1]);
            packet.extend_from_slice(frame);
            let mut audio = Audio::with_channels(
                AudioStream {
                    codec: AudioCodec::Dts,
                    stream_number: 0,
                    channels,
                    lpcm: None,
                },
                output_channels,
            )
            .unwrap();
            let mut emitted = false;
            audio
                .push(&packet, Some(90_000), |info, pcm| {
                    assert_eq!(info.sample_frames, 256, "mode {mode}");
                    assert_eq!(pcm.len(), 256 * usize::from(output_channels) * 2);
                    assert!(pcm.iter().all(|&value| value == 0), "mode {mode}");
                    emitted = true;
                    Ok(())
                })
                .unwrap_or_else(|error| panic!("mode {mode} output {output_channels}: {error}"));
            assert!(emitted, "mode {mode} output {output_channels}");
        }
    }
}

#[test]
fn each_primary_channel_reaches_its_output_speakers() {
    assert_eq!(
        IMPULSES.len(),
        PRIMARY_COUNTS
            .iter()
            .map(|&count| usize::from(count))
            .sum::<usize>()
            * 96
    );
    let mut frame_index = 0;
    for (mode, &channels) in PRIMARY_COUNTS.iter().enumerate() {
        for (source, &expected) in expected_routes(mode).iter().enumerate() {
            let frame = &IMPULSES[frame_index * 96..(frame_index + 1) * 96];
            frame_index += 1;
            let mut packet = Vec::with_capacity(4 + frame.len());
            packet.extend_from_slice(&[0x88, 1, 0, 1]);
            packet.extend_from_slice(frame);
            for output_channels in [2_u8, 6] {
                let mut audio = Audio::with_channels(
                    AudioStream {
                        codec: AudioCodec::Dts,
                        stream_number: 0,
                        channels,
                        lpcm: None,
                    },
                    output_channels,
                )
                .unwrap();
                let mut observed = 0_u8;
                audio
                    .push(&packet, Some(90_000), |info, pcm| {
                        assert_eq!(info.sample_frames, 256);
                        for sample_frame in pcm.chunks_exact(usize::from(output_channels) * 2) {
                            for (speaker, sample) in
                                sample_frame.as_chunks::<2>().0.iter().enumerate()
                            {
                                if i16::from_le_bytes([sample[0], sample[1]]) != 0 {
                                    observed |= 1 << speaker;
                                }
                            }
                        }
                        Ok(())
                    })
                    .unwrap_or_else(|error| panic!("mode {mode} source {source}: {error}"));
                let expected = if output_channels == 6 {
                    expected
                } else {
                    u8::from(expected & (1 | 4 | 16) != 0)
                        | (u8::from(expected & (2 | 4 | 32) != 0) << 1)
                };
                assert_eq!(
                    observed, expected,
                    "mode {mode} source {source} output {output_channels}"
                );
            }
        }
    }
}

#[test]
fn flagged_sum_difference_routes_restored_speakers() {
    for (frame, channels, output_channels, expected_mask) in [
        (
            &include_bytes!("../../../testdata/dts/front-sumdiff-stereo.dts")[..],
            2,
            2,
            1_u8,
        ),
        (
            &include_bytes!("../../../testdata/dts/surround-sumdiff-quad.dts")[..],
            4,
            6,
            1 | 2 | 16,
        ),
    ] {
        let mut packet = Vec::with_capacity(4 + frame.len());
        packet.extend_from_slice(&[0x88, 1, 0, 1]);
        packet.extend_from_slice(frame);
        let mut audio = Audio::with_channels(
            AudioStream {
                codec: AudioCodec::Dts,
                stream_number: 0,
                channels,
                lpcm: None,
            },
            output_channels,
        )
        .unwrap();
        let mut observed = 0_u8;
        audio
            .push(&packet, Some(90_000), |_, pcm| {
                for sample_frame in pcm.chunks_exact(usize::from(output_channels) * 2) {
                    for (speaker, sample) in sample_frame.as_chunks::<2>().0.iter().enumerate() {
                        if i16::from_le_bytes([sample[0], sample[1]]) != 0 {
                            observed |= 1 << speaker;
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(observed, expected_mask);
    }
}
