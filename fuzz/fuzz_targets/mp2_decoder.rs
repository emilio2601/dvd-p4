#![no_main]
use dvd_p4_mp2::{Decoder, Workspace};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut decoder = Decoder::new();
    let mut work = Workspace::default();
    let mut pcm = [0.25; 2304];
    let mut offset = 0;
    for _ in 0..4 {
        pcm.fill(0.25);
        match decoder.decode_frame(&data[offset..], &mut pcm, &mut work) {
            Ok(info) => {
                assert!(info.bytes_consumed > 0);
                assert!(
                    pcm[..info.samples_written]
                        .iter()
                        .all(|x| x.is_finite() && (-1.0..=1.0).contains(x))
                );
                assert!(pcm[info.samples_written..].iter().all(|&x| x == 0.25));
                offset += info.bytes_consumed;
            }
            Err(_) => {
                assert!(pcm.iter().all(|&x| x == 0.25));
                break;
            }
        }
    }
});
