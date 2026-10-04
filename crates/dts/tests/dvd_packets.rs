//! Generated VOB verifies the DVD packet boundary against an independent mux.
//! See testdata/dts/manifest.json for the fixture generator.
use dvd_p4_dts::{DvdFrameAssembler, DvdPacketHeader, MAX_FRAME_LEN};
use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};

#[test]
fn generated_vob_points_to_each_first_dts_frame() {
    let bytes = include_bytes!("../../../testdata/dts/stereo48.vob");
    let mut scratch = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut scratch);
    let mut offset = 0;
    let mut dts_packets = 0;
    let mut continued = 0;
    let mut assembled = Vec::new();
    let mut timestamped_frames = 0;
    let mut frames = DvdFrameAssembler::new(0).unwrap();
    let mut external = DvdFrameAssembler::with_storage(0, vec![0; MAX_FRAME_LEN]).unwrap();
    let mut external_bytes = Vec::new();
    while offset < bytes.len() {
        let progress = parser.push(&bytes[offset..]);
        assert!(progress.consumed > 0, "parser made no progress at {offset}");
        offset += progress.consumed;
        match progress.status {
            Status::NeedInput
            | Status::Event(
                Event::Pack { .. }
                | Event::Skipped { .. }
                | Event::Video { .. }
                | Event::Audio { .. }
                | Event::End,
            ) => {}
            Status::Event(Event::PrivateStream1 {
                payload, pts_90khz, ..
            }) => {
                let header = DvdPacketHeader::parse(payload).unwrap();
                assert_eq!(header.stream_number, 0);
                if let Some(first) = header.first_frame_offset {
                    assert_eq!(&payload[first..first + 4], &[0x7f, 0xfe, 0x80, 0x01]);
                    continued += usize::from(first > 4);
                }
                frames
                    .push_packet(payload, pts_90khz, |frame, frame_pts| {
                        assembled.extend_from_slice(frame.bytes);
                        timestamped_frames += usize::from(frame_pts.is_some());
                        Ok::<(), ()>(())
                    })
                    .unwrap();
                external
                    .push_packet(payload, pts_90khz, |frame, _| {
                        external_bytes.extend_from_slice(frame.bytes);
                        Ok::<(), ()>(())
                    })
                    .unwrap();
                dts_packets += 1;
            }
            Status::Error(error) => panic!("VOB parse at {offset}: {error:?}"),
        }
    }
    parser.finish().unwrap();
    frames.finish().unwrap();
    external.finish().unwrap();
    assert_eq!(
        assembled,
        include_bytes!("../../../testdata/dts/stereo48.dts")
    );
    assert_eq!(external_bytes, assembled);
    assert!(timestamped_frames > 0);
    assert!(dts_packets >= 2);
    assert!(continued > 0);
}
