//! Manual synthetic prefixes. See docs/AC3.md for fixture provenance.
use dvd_p4_ac3::{Error, Frame, FrameHeader};

#[test]
fn reads_boundary_metadata() {
    let header = FrameHeader::parse(&[0x0b, 0x77, 0x12, 0x34, 0x1e, 0x45]).unwrap();
    assert_eq!(header.crc1, 0x1234);
    assert_eq!(header.sample_rate_hz, 48_000);
    assert_eq!(header.bit_rate_bps, 448_000);
    assert_eq!(header.frame_len, 1792);
    assert_eq!(header.bsid, 8);
    assert_eq!(header.bsmod, 5);
}

#[test]
fn sizes_cover_rate_group_transitions_and_rounding() {
    // Independently selected expected byte lengths. No production helpers.
    for (code, rate, bytes) in [
        (0x00, 32_000, 128),
        (0x07, 56_000, 224),
        (0x08, 64_000, 256),
        (0x10, 128_000, 512),
        (0x18, 256_000, 1024),
        (0x20, 512_000, 2048),
        (0x22, 576_000, 2304),
        (0x25, 640_000, 2560),
        (0x40, 32_000, 138),
        (0x41, 32_000, 140),
        (0x5e, 448_000, 1950),
        (0x5f, 448_000, 1952),
        (0x64, 640_000, 2786),
        (0x65, 640_000, 2788),
        (0x80, 32_000, 192),
        (0xa5, 640_000, 3840),
    ] {
        let header = FrameHeader::parse(&[0x0b, 0x77, 0, 0, code, 0x40]).unwrap();
        assert_eq!(header.bit_rate_bps, rate, "code {code}");
        assert_eq!(header.frame_len, bytes, "code {code}");
    }
}

#[test]
fn exhausts_rate_and_size_codes() {
    for code in 0..=u8::MAX {
        let result = FrameHeader::parse(&[0x0b, 0x77, 0, 0, code, 0x40]);
        if code >> 6 == 3 {
            assert_eq!(result, Err(Error::ReservedSampleRate));
        } else if code & 63 > 37 {
            assert_eq!(result, Err(Error::InvalidFrameSizeCode { code: code & 63 }));
        } else {
            let header = result.unwrap();
            assert!((128..=3840).contains(&header.frame_len));
            assert_eq!(header.frame_len % 2, 0);
            assert_eq!(
                header.sample_rate_hz,
                [48_000, 44_100, 32_000][usize::from(code >> 6)]
            );
        }
    }
}

#[test]
fn checks_all_versions_and_service_modes() {
    for byte in 0..=u8::MAX {
        let result = FrameHeader::parse(&[0x0b, 0x77, 0, 0, 0, byte]);
        if byte >> 3 <= 8 {
            let header = result.unwrap();
            assert_eq!(header.bsid, byte >> 3);
            assert_eq!(header.bsmod, byte & 7);
        } else {
            assert_eq!(
                result,
                Err(Error::UnsupportedBitstreamId { bsid: byte >> 3 })
            );
        }
    }
    // E-AC-3 fields must not be interpreted as legacy rate and size codes.
    assert_eq!(
        FrameHeader::parse(&[0x0b, 0x77, 0, 0, 0xff, 0x80]),
        Err(Error::UnsupportedBitstreamId { bsid: 16 })
    );
}

#[test]
fn rejects_bad_sync_and_swapped_bytes() {
    for (first, second) in [(0, 0), (0x77, 0x0b), (0x0b, 0x76)] {
        assert_eq!(
            FrameHeader::parse(&[first, second, 0, 0, 0, 0x40]),
            Err(Error::InvalidSyncword {
                actual: u16::from_be_bytes([first, second])
            })
        );
    }
}

#[test]
fn checks_every_truncated_prefix_and_frame() {
    let mut bytes = [0; 128];
    bytes[..6].copy_from_slice(&[0x0b, 0x77, 0, 0, 0, 0x40]);
    for length in 0..128 {
        assert_eq!(
            Frame::parse(&bytes[..length]),
            Err(Error::Truncated {
                required: if length < 6 { 6 } else { 128 },
                actual: length,
            })
        );
    }
    assert_eq!(Frame::parse(&bytes).unwrap().0.bytes, bytes);
}

#[test]
fn splits_consecutive_frames_without_scanning_payload() {
    let mut input = [0; 259];
    let prefix = [0x0b, 0x77, 0, 0, 0, 0x40];
    input[..6].copy_from_slice(&prefix);
    input[40..46].copy_from_slice(&prefix); // False syncword in opaque body.
    input[128..134].copy_from_slice(&prefix);
    input[256..].copy_from_slice(&[1, 2, 3]);
    let (first, tail) = Frame::parse(&input).unwrap();
    assert_eq!(first.bytes, &input[..128]);
    let (second, tail) = Frame::parse(tail).unwrap();
    assert_eq!(second.bytes, &input[128..256]);
    assert_eq!(tail, &[1, 2, 3]);
}
