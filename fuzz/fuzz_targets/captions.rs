#![no_main]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|bytes: &[u8]| {
    let mut decoder = dvd_p4_cea608::Decoder::default();
    if let Ok(Some(packet)) = dvd_p4_cea608::Packet::parse(bytes) {
        assert!(packet.fields().len() <= 63);
        for field in packet.fields() {
            assert!(field.index < 2);
            decoder.push(usize::from(field.index), field.pair);
        }
    }
    for pair in bytes.as_chunks::<3>().0 {
        decoder.push(usize::from(pair[0] & 3), [pair[1], pair[2]]);
    }
    let _ = decoder.screens();
});
