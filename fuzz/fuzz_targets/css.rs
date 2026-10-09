#![no_main]
use dvd_p4_mmc::css::{Copyright, KeyResponse, ReportKey, disc_key_block};
use libfuzzer_sys::fuzz_target;
fuzz_target!(|data: &[u8]| {
    for kind in [
        ReportKey::Agid,
        ReportKey::Challenge,
        ReportKey::Key1,
        ReportKey::Title,
        ReportKey::Asf,
        ReportKey::Rpc,
        ReportKey::Invalidate,
    ] {
        let _ = KeyResponse::parse(kind, data);
    }
    let _ = Copyright::parse(data);
    let _ = disc_key_block(data);
    if data.len() >= 2053 {
        let mut sector: [u8; 2048] = data[..2048].try_into().unwrap();
        dvd_p4_css::descramble(&mut sector, data[2048..2053].try_into().unwrap());
    }
});
