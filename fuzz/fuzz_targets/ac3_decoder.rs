#![no_main]
use dvd_p4_ac3::{Decoder, Frame, Workspace, MAX_CHANNELS, SAMPLES_PER_FRAME};
use libfuzzer_sys::fuzz_target;
#[path = "../../crates/ac3/tests/support/mod.rs"]
mod support;

fuzz_target!(|data: &[u8]| {
    let mut decoder = Decoder::new();
    let mut work = Workspace::default();
    let mut pcm = [0.375; MAX_CHANNELS*SAMPLES_PER_FRAME];
    match decoder.decode_frame(data, &mut pcm, &mut work) {
        Ok(info) => assert!(pcm[..info.samples_written].iter().all(|x| x.is_finite() && (-1.0..=1.0).contains(x))),
        Err(_) => assert!(pcm.iter().all(|&x| x == 0.375)),
    }
    // Repair only CRCs to let mutations reach bounded syntax and DSP paths.
    // This helper uses independent polynomial division, not codec internals.
    if let Ok((frame, _)) = Frame::parse(data) {
        let mut bytes = frame.bytes.to_vec();
        support::repair_crc(&mut bytes);
        decoder.reset();
        pcm.fill(0.375);
        match decoder.decode_frame(&bytes, &mut pcm, &mut work) {
            Ok(info) => assert!(pcm[..info.samples_written].iter().all(|x| x.is_finite() && (-1.0..=1.0).contains(x))),
            Err(_) => assert!(pcm.iter().all(|&x| x == 0.375)),
        }
    }
});
