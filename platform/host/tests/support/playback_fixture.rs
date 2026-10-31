// Shared inputs for host and P4 output integration. Expected samples are literals.
// Codec syntax and numerical coverage remain in the codec suites.

#[derive(Clone, Copy)]
pub struct Case {
    pub pts: u32,
    source_pair: [u8; 4],
    pcm_pair: [u8; 4],
}

pub const CASES: [Case; 2] = [
    Case {
        pts: 0,
        source_pair: [0, 0, 0, 0],
        pcm_pair: [0, 0, 0, 0],
    },
    Case {
        pts: 90_000,
        source_pair: [0x12, 0x34, 0xfe, 0xdc],
        pcm_pair: [0x34, 0x12, 0xdc, 0xfe],
    },
];

pub fn gray_video() -> Vec<u8> {
    include_str!("../../../../testdata/generated/streams/intra-16x16-gray.hex")
        .split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).unwrap())
        .collect()
}

// Independently packed PES headers: H.222.0 (10/2014), 2.4.3.6 and 2.4.3.7.
pub fn pes(id: u8, pts: u32, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 8).unwrap().to_be_bytes();
    let mut bytes = vec![0, 0, 1, id, length[0], length[1], 0x80, 0x80, 5];
    bytes.extend([
        0x21 | u8::try_from((pts >> 29) & 0x0e).unwrap(),
        u8::try_from((pts >> 22) & 255).unwrap(),
        u8::try_from((pts >> 14) & 0xfe).unwrap() | 1,
        u8::try_from((pts >> 7) & 255).unwrap(),
        u8::try_from((pts << 1) & 0xfe).unwrap() | 1,
    ]);
    bytes.extend(payload);
    bytes
}

pub fn gray_lpcm(case: Case) -> Vec<u8> {
    let mut stream = pes(0xe0, case.pts, &gray_video());
    // One 80-frame, 48 kHz, 16-bit stereo LPCM unit. Pointer origin and
    // packing references are in docs/AUDIO_FORMATS.md, DVD LPCM.
    let mut audio = vec![0xa0, 1, 0, 4, 0, 1, 0x80];
    for _ in 0..80 {
        audio.extend(case.source_pair);
    }
    stream.extend(pes(0xbd, case.pts, &audio));
    stream
}

pub fn expected_pcm(case: Case) -> Vec<u8> {
    case.pcm_pair.repeat(80)
}

// Independent fixture composition from H.262 (02/2000), 6.2.3 and 6.1.1.11.
// Keep the generated I and backward-only B syntax; change temporal_reference
// to coded I2 B0 B1. Only I2 carries PES PTS. All three pictures are gray.
pub fn leading_b_startup_stream(nav_pts: u32, first_b_pts: Option<u64>) -> Vec<u8> {
    #[allow(clippy::cast_possible_truncation)] // PTS fields select low bytes.
    fn packet(ps: &mut Vec<u8>, payload: &[u8], pts: Option<u64>) {
        let length = u16::try_from(payload.len() + 3 + usize::from(pts.is_some()) * 5).unwrap();
        ps.extend([0, 0, 1, 0xe0]);
        ps.extend(length.to_be_bytes());
        ps.extend([
            0x80,
            if pts.is_some() { 0x80 } else { 0 },
            if pts.is_some() { 5 } else { 0 },
        ]);
        if let Some(pts) = pts {
            ps.extend([
                0x21 | (((pts >> 30) as u8 & 7) << 1),
                (pts >> 22) as u8,
                ((pts >> 15) as u8 & 0x7f) << 1 | 1,
                (pts >> 7) as u8,
                (pts as u8 & 0x7f) << 1 | 1,
            ]);
        }
        ps.extend(payload);
    }
    let bytes: Vec<u8> =
        include_str!("../../../../testdata/generated/streams/progressive-b-16x16-ibbp.hex")
            .split_ascii_whitespace()
            .map(|s| u8::from_str_radix(s, 16).unwrap())
            .collect();
    let pictures: Vec<_> = bytes
        .windows(4)
        .enumerate()
        .filter_map(|(i, b)| (b == [0, 0, 1, 0]).then_some(i))
        .collect();
    let mut intra = bytes[..pictures[1]].to_vec();
    intra[pictures[0] + 5] |= 0x80; // I temporal_reference = 2.
    // H.262 6.2.2.6: zero time code, marker bit, closed_gop, no broken_link.
    intra.splice(pictures[0]..pictures[0], [0, 0, 1, 0xb8, 0, 8, 0, 0x40]);
    let mut backward = bytes[pictures[3]..bytes.len() - 4].to_vec();
    let mut ps = include_bytes!("../../../../testdata/generated/nav/stills.bin")[..2048].to_vec();
    // Length-delimited padding before the two private_stream_2 NAV packets.
    ps[..6].copy_from_slice(&[0, 0, 1, 0xbe, 0, 32]);
    // DVDInfo PCI_GI 0x0c/0x10: VOBU presentation start/end.
    ps[0x39..0x3d].copy_from_slice(&nav_pts.to_be_bytes());
    ps[0x3d..0x41].copy_from_slice(&(nav_pts + 10_800).to_be_bytes());
    packet(&mut ps, &intra, Some(u64::from(nav_pts) + 7200));
    backward[5] &= 0x3f; // B temporal_reference = 0.
    packet(&mut ps, &backward, first_b_pts);
    backward[5] |= 0x40; // B temporal_reference = 1.
    backward.extend([0, 0, 1, 0xb7]);
    packet(&mut ps, &backward, None);
    ps
}

// Keep one selected video stream. A different stream carries a truncated
// sequence header and a conflicting PTS; neither may reach the decoder.
pub fn selected_video_startup_stream(id: u8) -> Vec<u8> {
    let mut ps = leading_b_startup_stream(90_000, None);
    let first_end = 2048 + 6 + usize::from(u16::from_be_bytes([ps[2052], ps[2053]]));
    let headers: Vec<_> = ps
        .windows(4)
        .enumerate()
        .filter_map(|(offset, bytes)| (bytes == [0, 0, 1, 0xe0]).then_some(offset))
        .collect();
    for offset in headers {
        ps[offset + 3] = id;
    }
    let other = if id == 0xe0 { 0xe1 } else { 0xe0 };
    ps.splice(first_end..first_end, pes(other, 0, &[0, 0, 1, 0xb3, 0]));
    ps
}
