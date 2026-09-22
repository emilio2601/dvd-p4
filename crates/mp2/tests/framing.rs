//! Manual header expectations from ISO/IEC 11172-3:1993, 2.4.2.3.
use dvd_p4_mp2::{ChannelMode, Error, Frame, FrameHeader};

#[test]
fn reads_metadata_and_padding_without_reading_audio() {
    for (prefix, rate, bitrate, size, mode, crc) in [
        (
            [0xff, 0xfd, 0xa4, 0x00],
            48000,
            192_000,
            576,
            ChannelMode::Stereo,
            false,
        ),
        (
            [0xff, 0xfc, 0xc2, 0x70],
            44100,
            256_000,
            836,
            ChannelMode::JointStereo,
            true,
        ),
        (
            [0xff, 0xfd, 0x28, 0xc0],
            32000,
            48000,
            216,
            ChannelMode::Mono,
            false,
        ),
        (
            [0xff, 0xfd, 0xea, 0x80],
            32000,
            384_000,
            1729,
            ChannelMode::DualChannel,
            false,
        ),
    ] {
        let header = FrameHeader::parse(&prefix).unwrap();
        assert_eq!(header.sample_rate_hz, rate);
        assert_eq!(header.bit_rate_bps, bitrate);
        assert_eq!(header.frame_len, size);
        assert_eq!(header.mode, mode);
        assert_eq!(header.has_crc, crc);
    }
}

#[test]
fn rejects_other_versions_layers_and_reserved_header_fields() {
    for (prefix, expected) in [
        ([0, 0xfd, 0xa4, 0], Error::InvalidSyncword),
        ([0xff, 0xe5, 0xa4, 0], Error::UnsupportedVersion { code: 0 }),
        ([0xff, 0xed, 0xa4, 0], Error::UnsupportedVersion { code: 1 }),
        ([0xff, 0xf5, 0xa4, 0], Error::UnsupportedVersion { code: 2 }),
        ([0xff, 0xf9, 0xa4, 0], Error::UnsupportedLayer { code: 0 }),
        ([0xff, 0xfb, 0xa4, 0], Error::UnsupportedLayer { code: 1 }),
        ([0xff, 0xff, 0xa4, 0], Error::UnsupportedLayer { code: 3 }),
        ([0xff, 0xfd, 0x04, 0], Error::FreeFormat),
        ([0xff, 0xfd, 0xf4, 0], Error::ReservedBitrate),
        ([0xff, 0xfd, 0xac, 0], Error::ReservedSampleRate),
        ([0xff, 0xfd, 0xa4, 2], Error::ReservedEmphasis),
        (
            [0xff, 0xfd, 0xa4, 1],
            Error::UnsupportedEmphasis { code: 1 },
        ),
        (
            [0xff, 0xfd, 0xa4, 3],
            Error::UnsupportedEmphasis { code: 3 },
        ),
    ] {
        assert_eq!(FrameHeader::parse(&prefix), Err(expected));
    }
}

#[test]
fn validates_every_indexed_bitrate_mode_combination() {
    for rate in 1..=14 {
        for mode in 0..4 {
            let header = FrameHeader::parse(&[0xff, 0xfd, rate << 4 | 4, mode << 6]);
            let invalid = if mode == 3 {
                rate > 10
            } else {
                matches!(rate, 1 | 2 | 3 | 5)
            };
            assert_eq!(header.is_err(), invalid, "rate={rate} mode={mode}");
            if invalid {
                assert_eq!(header, Err(Error::InvalidBitrateMode));
            }
        }
    }
}

#[test]
fn bounds_and_splits_frames_without_searching_for_sync() {
    let mut input = vec![0; 1155];
    input[..4].copy_from_slice(&[0xff, 0xfd, 0xa4, 0]);
    input[40..44].copy_from_slice(&[0xff, 0xfd, 0xa4, 0]);
    input[576..580].copy_from_slice(&[0xff, 0xfd, 0xa4, 0]);
    input[1152..].copy_from_slice(&[1, 2, 3]);
    for length in 0..576 {
        assert_eq!(
            Frame::parse(&input[..length]),
            Err(Error::Truncated {
                required: if length < 4 { 4 } else { 576 },
                actual: length,
            })
        );
    }
    let (frame, rest) = Frame::parse(&input).unwrap();
    assert_eq!(frame.bytes, &input[..576]);
    let (frame, rest) = Frame::parse(rest).unwrap();
    assert_eq!(frame.bytes, &input[576..1152]);
    assert_eq!(rest, &[1, 2, 3]);
}
