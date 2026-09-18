//! Hand-built menu tables. No production encoders or tables are used.
use dvd_p4_dvd_ifo::{Aspect, VideoManager};
fn word(b: &mut [u8], at: usize, n: u16) {
    b[at..at + 2].copy_from_slice(&n.to_be_bytes());
}
fn dword(b: &mut [u8], at: usize, n: u32) {
    b[at..at + 4].copy_from_slice(&n.to_be_bytes());
}
fn fixture() -> Vec<u8> {
    let mut b = vec![0; 6144];
    b[..12].copy_from_slice(b"DVDVIDEO-VMG");
    dword(&mut b, 0x1c, 2);
    dword(&mut b, 0x80, 0x3ff);
    word(&mut b, 0x3e, 1);
    dword(&mut b, 0x84, 0x200);
    b[0x100] = 0x4f; // NTSC 16:9, both conversions prohibited.
    dword(&mut b, 0xc4, 1);
    word(&mut b, 2048, 1);
    dword(&mut b, 2052, 19);
    b[2057] = 1;
    word(&mut b, 2058, 1);
    b[2062] = 1;
    b[2063] = 1;
    dword(&mut b, 0xc8, 2);
    word(&mut b, 4096, 1);
    dword(&mut b, 4100, 267);
    b[4104..4106].copy_from_slice(b"en");
    b[4107] = 0x80;
    dword(&mut b, 4108, 16);
    word(&mut b, 4112, 1);
    dword(&mut b, 4116, 251);
    b[4120] = 0x82;
    dword(&mut b, 4124, 16);
    // Command-only PGC with a single JumpTT 1 command.
    word(&mut b, 4128 + 0xe4, 236);
    word(&mut b, 4364, 1);
    word(&mut b, 4370, 15);
    b[4372..4380].copy_from_slice(&[0x30, 2, 0, 0, 0, 1, 0, 0]);
    dword(&mut b, 4100, 283);
    dword(&mut b, 4116, 267);
    b
}
#[test]
fn reads_language_entry_commands_and_anamorphic_metadata() {
    let b = fixture();
    let v = VideoManager::parse(&b).unwrap();
    assert_eq!(v.menu_video().unwrap().aspect, Aspect::Wide);
    assert!(!v.menu_video().unwrap().letterbox_allowed);
    assert_eq!(v.first_play().unwrap().unwrap().cell_count(), 0);
    let language = v.menus().unwrap().unwrap().preferred(*b"fr").unwrap();
    assert_eq!(language.code, *b"en");
    assert_eq!(language.entry(2).unwrap(), 1);
    assert_eq!(
        language.pgc(1).unwrap().commands(0).unwrap().as_slice(),
        &[[0x30, 2, 0, 0, 0, 1, 0, 0]]
    );
    assert!(language.pgc(0).is_err());
    assert!(language.entry(3).is_err());
}
#[test]
fn rejects_truncated_and_cross_language_offsets() {
    let b = fixture();
    for n in 0..b.len() {
        assert!(VideoManager::parse(&b[..n]).is_err());
    }
    let mut bad = b.clone();
    dword(&mut bad, 4108, 8);
    assert!(VideoManager::parse(&bad).unwrap().menus().is_err());
    let mut bad = b;
    dword(&mut bad, 4116, 9000);
    assert!(VideoManager::parse(&bad).unwrap().menus().is_err());
}
