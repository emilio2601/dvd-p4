#![no_main]
use dvd_p4_dts::{CoreHeader, DvdFrameAssembler, DvdPacketHeader, Frame};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(frame) = Frame::parse(data) {
        assert_eq!(frame.bytes.len(), frame.header.frame_len);
        let _ = CoreHeader::parse(frame.bytes);
    }
    if !data.is_empty() {
        let mut packet = data.to_vec();
        packet[0] = 0x88;
        let _ = DvdPacketHeader::parse(&packet);
        let mut assembler = DvdFrameAssembler::new(0).unwrap();
        let _ = assembler.push_packet(&packet, None, |frame, _| {
            assert_eq!(frame.bytes.len(), frame.header.frame_len);
            Ok::<(), ()>(())
        });
    }
});
