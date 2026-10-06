//! An altered project-generated frame checks final DTS sample trimming.

use dvd_p4_dvd_ifo::{AudioCodec, AudioStream};
use dvd_p4_playback::audio::Audio;

#[test]
fn termination_frame_emits_only_valid_samples() {
    let source = include_bytes!("../../../testdata/dts/stereo48.dts");
    let mut frame = source[..1024].to_vec();
    // ETSI TS 102 114 V1.4.1, 5.3.1: FTYPE=0 and SHORT=4 omit five PCM samples.
    frame[4] = 0x10;
    let mut packet = Vec::with_capacity(frame.len() + 4);
    packet.extend_from_slice(&[0x88, 1, 0, 1]);
    packet.extend_from_slice(&frame);
    let mut audio = Audio::with_channels(
        AudioStream {
            codec: AudioCodec::Dts,
            stream_number: 0,
            channels: 2,
            lpcm: None,
        },
        2,
    )
    .unwrap();
    let mut emitted = false;
    audio
        .push(&packet, Some(90_000), |info, pcm| {
            assert_eq!(info.first_sample, 0);
            assert_eq!(info.sample_frames, 507);
            assert_eq!(pcm.len(), 507 * 4);
            emitted = true;
            Ok(())
        })
        .unwrap();
    assert!(emitted);
    assert_eq!(audio.finish(false).unwrap(), 0);
}

#[test]
fn partial_subsubframe_emits_six_blocks_less_deficit() {
    let frame = include_bytes!("../../../testdata/dts/termination-mono.dts");
    let mut packet = Vec::with_capacity(frame.len() + 4);
    packet.extend_from_slice(&[0x88, 1, 0, 1]);
    packet.extend_from_slice(frame);
    let mut audio = Audio::with_channels(
        AudioStream {
            codec: AudioCodec::Dts,
            stream_number: 0,
            channels: 1,
            lpcm: None,
        },
        2,
    )
    .unwrap();
    let mut emitted = false;
    audio
        .push(&packet, Some(90_000), |info, pcm| {
            assert_eq!(info.sample_frames, 187);
            assert_eq!(pcm.len(), 187 * 4);
            assert!(pcm.iter().all(|&sample| sample == 0));
            emitted = true;
            Ok(())
        })
        .unwrap();
    assert!(emitted);
}

#[test]
fn termination_frame_follows_normal_frame_without_clock_gap() {
    let source = include_bytes!("../../../testdata/dts/stereo48.dts");
    let mut normal = Vec::with_capacity(1028);
    normal.extend_from_slice(&[0x88, 1, 0, 1]);
    normal.extend_from_slice(&source[..1024]);
    let mut termination = normal.clone();
    termination[8] = 0x10; // FTYPE=0, SHORT=4: five fewer valid samples.
    let mut audio = Audio::with_channels(
        AudioStream {
            codec: AudioCodec::Dts,
            stream_number: 0,
            channels: 2,
            lpcm: None,
        },
        2,
    )
    .unwrap();
    let mut outputs = Vec::new();
    audio
        .push(&normal, Some(90_000), |info, _| {
            outputs.push(info);
            Ok(())
        })
        .unwrap();
    audio
        .push(&termination, None, |info, _| {
            outputs.push(info);
            Ok(())
        })
        .unwrap();
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].first_sample, 0);
    assert_eq!(outputs[0].sample_frames, 512);
    assert_eq!(outputs[0].first_tick_720khz, 720_000);
    assert_eq!(outputs[1].first_sample, 512);
    assert_eq!(outputs[1].sample_frames, 507);
    assert_eq!(outputs[1].first_tick_720khz, 720_000 + 512 * 15);
}
