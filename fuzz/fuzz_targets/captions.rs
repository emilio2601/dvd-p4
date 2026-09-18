#![no_main]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|bytes: &[u8]| {
    let _ = dvd_p4_cea608::Packet::parse(bytes);
    let mut decoder = dvd_p4_cea608::Decoder::default();
    for pair in bytes.as_chunks::<3>().0 {
        decoder.push(usize::from(pair[0] & 3), [pair[1], pair[2]]);
    }
    let _ = decoder.screens();
});
