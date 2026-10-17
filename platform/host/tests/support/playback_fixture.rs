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
