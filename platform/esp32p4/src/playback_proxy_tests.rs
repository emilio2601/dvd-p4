fn overlay_pixels(size: (u16, u16), data: &[u8]) -> crate::playback_engine::SubtitlePixels {
    let mut pixels = PsramBuffer::try_allocate(data.len()).unwrap();
    pixels.as_mut().copy_from_slice(data);
    crate::playback_engine::SubtitlePixels {
        rectangle: dvd_p4_companion_protocol::overlay::OverlayRect {
            x: 0,
            y: 0,
            width: size.0,
            height: size.1,
        },
        pixels,
    }
}
use super::*;
use std::io::{self, Cursor};

#[derive(Default)]
struct MemoryLink {
    input: Cursor<Vec<u8>>,
    output: Vec<u8>,
}
impl Read for MemoryLink {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.input.read(dst)
    }
}
impl ReceiveLink for MemoryLink {
    fn read_available(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.read(dst)
    }
}
impl Write for MemoryLink {
    fn write(&mut self, src: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(src);
        Ok(src.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn ready() -> (RemoteMmcTransport<MemoryLink>, PlaybackControl) {
    let mut peer = RemoteMmcTransport::new(MemoryLink::default());
    let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
    control.install_route(&[true, true]).unwrap();
    control.commit_epoch(1).unwrap();
    peer.audio_epoch = Some(1);
    peer.video_epoch = Some(1);
    (peer, control)
}

#[test]
fn wide_audio_is_split_at_frame_boundaries_with_advancing_timestamps() {
    let (mut remote, mut control) = ready();
    let config = AudioConfig {
        epoch: 2,
        sample_rate: 48_000,
        channels: 6,
        format: dvd_p4_player_core::presentation::SampleFormat::Signed24LittleEndian,
    };
    let samples = vec![0x35; 1_000 * config.bytes_per_frame()];
    {
        let mut peer = RemotePorts {
            remote: &mut remote,
            control: &mut control,
        };
        peer.configure_audio(config).unwrap();
        peer.audio_credit = 1_000;
        peer.send_audio(90_000, 48_000, &samples).unwrap();
        assert_eq!(peer.audio_credit, 0);
    }

    let mut wire = Cursor::new(remote.link.output);
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::AudioConfig
    );
    let first = read_frame(&mut wire).unwrap();
    let second = read_frame(&mut wire).unwrap();
    assert_eq!(first.header.kind, FrameKind::AudioData);
    assert_eq!(second.header.kind, FrameKind::AudioData);
    let first = dvd_p4_companion_protocol::decode_audio_data(config, &first.payload).unwrap();
    let second = dvd_p4_companion_protocol::decode_audio_data(config, &second.payload).unwrap();
    let first_frames =
        (MAX_FRAME_PAYLOAD as usize - AUDIO_DATA_PREFIX_LEN) / config.bytes_per_frame();
    assert_eq!(first.frames as usize, first_frames);
    assert_eq!(second.frames as usize, 1_000 - first_frames);
    assert_eq!(first.first_sample, 48_000);
    assert_eq!(second.first_sample, 48_000 + first_frames as u64);
    assert_eq!(first.pts_90khz, 90_000);
    assert_eq!(
        second.pts_90khz,
        90_000 + ((first_frames as u64 * 90_000 + 24_000) / 48_000)
    );
    assert_eq!(
        first.samples_le.len() + second.samples_le.len(),
        samples.len()
    );
}

#[test]
fn video_chunks_preserve_pixels_for_contiguous_and_padded_layouts() {
    use dvd_p4_mpeg2::{
        AspectRatio, DecodeLimits, FrameRate, IntraQuantizerMatrix, NonIntraQuantizerMatrix,
        SequenceParameters, StreamPosition,
    };
    for width in [128, 120] {
        let layout = FrameLayout::for_sequence(
            SequenceParameters {
                position: StreamPosition::byte(0),
                width,
                height: 128,
                bit_rate_value: 1,
                vbv_buffer_size_value: 1,
                intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
                non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
                aspect_ratio: AspectRatio::Ratio4By3,
                progressive_sequence: true,
                frame_rate: FrameRate::Fps25,
                frame_rate_extension_n: 0,
                frame_rate_extension_d: 0,
                low_delay: false,
            },
            DecodeLimits::default(),
        )
        .unwrap();
        let storage = (0..layout.allocation_len())
            .map(|index| index as u8)
            .collect::<Vec<_>>();
        let total = visible_frame_bytes(layout).unwrap();
        let mut expected = Vec::new();
        for (offset, stride, row_width, height) in [
            (0, layout.y_stride, width as usize, 128),
            (
                layout.cb_offset,
                layout.chroma_stride,
                width as usize / 2,
                64,
            ),
            (
                layout.cr_offset,
                layout.chroma_stride,
                width as usize / 2,
                64,
            ),
        ] {
            for row in 0..height {
                let start = offset + row * stride;
                expected.extend_from_slice(&storage[start..start + row_width]);
            }
        }
        let mut wire = MemoryLink::default();
        send_visible_frame(&mut wire, 7, layout, &storage, total).unwrap();
        let mut input = Cursor::new(wire.output);
        let mut pixels = Vec::new();
        while pixels.len() < total as usize {
            let frame = read_frame(&mut input).unwrap();
            assert_eq!(frame.header.id, 7);
            assert_eq!(frame.header.kind, FrameKind::VideoData);
            assert!(frame.payload.len() <= MAX_FRAME_PAYLOAD as usize);
            assert_eq!(frame.payload[..4], (pixels.len() as u32).to_le_bytes());
            pixels.extend_from_slice(&frame.payload[4..]);
            assert_eq!(
                frame.header.flags == FLAG_END,
                pixels.len() == total as usize
            );
            if pixels.len() == MAX_MMC_DATA_BYTES {
                assert_eq!(frame.payload.len(), MAX_FRAME_PAYLOAD as usize);
            }
        }
        assert_eq!(input.position() as usize, input.get_ref().len());
        assert_eq!(pixels, expected);
    }
}
fn pause_request(id: u8, epoch: u8, paused: u8) -> Vec<u8> {
    vec![
        b'D', b'4', b'A', b'V', 0x52, 0, 1, 0, id, 0, 0, 0, 8, 0, 0, 0, epoch, 0, 0, 0, paused, 0,
        0, 0,
    ]
}
#[test]
fn navigation_input_requires_first_play_and_is_consumed_once() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    let input = dvd_p4_companion_protocol::NavInput {
        epoch: 1,
        action: dvd_p4_companion_protocol::NavAction::Activate,
    };
    let mut request = MemoryLink::default();
    write_frame(
        &mut request,
        FrameHeader {
            kind: FrameKind::NavInput,
            flags: FLAG_END,
            id: 1,
            payload_len: dvd_p4_companion_protocol::NavInput::LEN as u32,
        },
        &input.encode(),
    )
    .unwrap();
    peer.link.input = Cursor::new(request.output);
    let frame = read_frame(&mut peer.link).unwrap();
    assert!(peer.accept_async(&frame).is_err());
    peer.first_play = true;
    peer.menu_input = true;
    assert!(peer.accept_async(&frame).unwrap());
    assert_eq!(peer.take_nav_input(), Some(input));
    assert_eq!(peer.take_nav_input(), None);
    assert!(peer.accept_async(&frame).is_err());
}

#[test]
fn stale_navigation_input_does_not_interrupt_or_activate_the_new_epoch() {
    use dvd_p4_companion_protocol::{NavAction, NavInput};
    let (mut remote, mut control) = ready();
    remote.first_play = true;
    remote.menu_input = true;
    remote.video_epoch = Some(2);
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    let mut frame = IncomingFrame {
        header: FrameHeader {
            kind: FrameKind::NavInput,
            flags: FLAG_END,
            id: 1,
            payload_len: NavInput::LEN as u32,
        },
        payload: NavInput {
            epoch: 1,
            action: NavAction::RootMenu,
        }
        .encode()
        .to_vec(),
    };
    assert!(peer.accept_async(&frame).unwrap());
    assert_eq!(peer.take_nav_input(), None);
    assert!(!peer.menu_interrupt_requested());
    assert!(peer.accept_async(&frame).is_err()); // Request IDs still cannot repeat.
    frame.header.id = 2;
    frame.payload = NavInput {
        epoch: 3,
        action: NavAction::Activate,
    }
    .encode()
    .to_vec();
    assert!(peer.accept_async(&frame).is_err()); // A future epoch is still invalid.
    let current = NavInput {
        epoch: 2,
        action: NavAction::Activate,
    };
    frame.payload = current.encode().to_vec();
    assert!(peer.accept_async(&frame).unwrap());
    assert_eq!(peer.take_nav_input(), Some(current));
    assert_eq!(peer.take_nav_input(), None);
}

#[test]
fn root_menu_input_interrupts_read_ahead_only_when_allowed() {
    let (mut remote, mut control) = ready();
    remote.first_play = true;
    remote.menu_input = true;
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    let input = dvd_p4_companion_protocol::NavInput {
        epoch: 1,
        action: dvd_p4_companion_protocol::NavAction::RootMenu,
    };
    let frame = IncomingFrame {
        header: FrameHeader {
            kind: FrameKind::NavInput,
            flags: FLAG_END,
            id: 1,
            payload_len: dvd_p4_companion_protocol::NavInput::LEN as u32,
        },
        payload: input.encode().to_vec(),
    };
    peer.set_root_menu_allowed(false);
    assert!(peer.accept_async(&frame).unwrap());
    assert!(!peer.menu_interrupt_requested());
    assert_eq!(peer.take_nav_input(), None);
    peer.set_root_menu_allowed(true);
    let mut allowed = frame;
    allowed.header.id = 2;
    assert!(peer.accept_async(&allowed).unwrap());
    assert!(peer.menu_interrupt_requested());
    assert_eq!(peer.take_nav_input(), Some(input));
    assert!(!peer.menu_interrupt_requested());
}

#[test]
fn menu_overlay_sends_only_the_active_rectangle() {
    let (mut remote, mut control) = ready();
    remote.menu_input = true;
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    let pixels = [0, 0, 0, 0, 1, 2, 3, 255, 0, 0, 0, 0, 4, 5, 6, 255];
    let mut cropped = overlay_pixels((2, 2), &pixels);
    cropped.rectangle.x = 7;
    cropped.rectangle.y = 9;
    peer.menu_overlay((16, 16), Some(&cropped), true).unwrap();
    let mut wire = Cursor::new(&peer.link.output);
    let frame = read_frame(&mut wire).unwrap();
    assert_eq!(frame.header.kind, FrameKind::MenuOverlay);
    assert_eq!(frame.header.flags, FLAG_END);
    assert_eq!(&frame.payload[..4], &1_u32.to_le_bytes());
    assert_eq!(&frame.payload[4..12], &[8, 0, 9, 0, 1, 0, 2, 0]);
    assert_eq!(&frame.payload[12..16], &[0; 4]);
    assert_eq!(frame.payload[16], 1);
    assert_eq!(&frame.payload[20..], &[1, 2, 3, 255, 4, 5, 6, 255]);
}

#[test]
fn pause_commands_cross_the_actual_adapter_without_board_access() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    for (id, paused) in [(1, 1), (2, 0)] {
        peer.link.input = Cursor::new(pause_request(id, 1, paused));
        let frame = read_frame(&mut peer.link).unwrap();
        assert!(peer.accept_async(&frame).unwrap());
        assert_eq!(peer.control.paused(), paused == 1);
        assert_eq!(peer.control.result(true).unwrap().epoch, 1);
        let mut expected = pause_request(id, 1, paused);
        expected[4] = 0x53;
        assert_eq!(peer.link.output, expected);
        peer.link.output.clear();
    }
    peer.link.input = Cursor::new(pause_request(3, 2, 1));
    let frame = read_frame(&mut peer.link).unwrap();
    assert!(peer.accept_async(&frame).is_err());
    assert!(!peer.control.paused());
    assert!(peer.link.output.is_empty());
}
#[test]
fn paused_end_waits_for_resume_before_sending_end_stream() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    peer.control.set_paused(true).unwrap();
    peer.link.input = Cursor::new(pause_request(1, 1, 0));
    peer.finish().unwrap();
    assert_eq!(peer.link.output[4], 0x53);
    assert_eq!(peer.link.output[20], 0);
    assert_eq!(peer.link.output[28], 0x42);
    assert!(!peer.control.paused());
}

#[test]
fn audio_requests_reject_unavailable_tracks_and_acknowledge_after_restart() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    peer.control.install_audio(5).unwrap();
    for (id, track) in [(1, 2), (2, 3)] {
        peer.link.input = Cursor::new(vec![
            b'D', b'4', b'A', b'V', 0x54, 0, 1, 0, id, 0, 0, 0, 2, 0, 0, 0, track, 0,
        ]);
        let request = read_frame(&mut peer.link).unwrap();
        assert!(peer.accept_async(&request).unwrap());
        if track == 2 {
            assert_eq!(peer.link.output[4], 0x55);
            assert_eq!(&peer.link.output[16..], &[1, 0, 0, 0, 1, 0, 5, 0]);
            assert!(!peer.control.restart_pending());
            peer.link.output.clear();
        } else {
            assert!(peer.link.output.is_empty());
            assert!(peer.control.restart_pending());
        }
    }
    peer.control.take_restart().unwrap();
    peer.audio_epoch = Some(2);
    peer.video_epoch = Some(2);
    peer.control.commit_epoch(2).unwrap();
    let token = peer.control.take_acknowledgement();
    ControlBackend::report_selection(&mut peer, token, true).unwrap();
    assert_eq!(peer.link.output[4], 0x51);
    assert_eq!(peer.link.output[8], 0);
    assert_eq!(peer.link.output[32], 0x55);
    assert_eq!(peer.link.output[36], 2);
    assert_eq!(&peer.link.output[44..52], &[2, 0, 0, 0, 3, 0, 5, 1]);
}

#[test]
fn handshake_applies_initial_audio_selection_without_track_one() {
    let mut input = vec![b'D', b'4', b'A', b'V', 2, 0, 1, 0, 0, 0, 0, 0, 32, 0, 0, 0];
    input.extend_from_slice(&[
        0, 0x40, 0, 0, 0, 0, 2, 0, 15, 0, 0, 0, 0, 0x77, 1, 0, 35, 0, 0xd0, 2, 0x40, 2, 3, 0, 1, 0,
        2, 0, 0, 0, 0, 0,
    ]);
    let mut peer = RemoteMmcTransport::new(MemoryLink {
        input: Cursor::new(input),
        output: Vec::new(),
    });
    let (mut control, first_play) = peer.handshake().unwrap();
    assert!(!first_play);
    assert_eq!(
        control.selection(),
        ChapterSelection {
            title: 1,
            chapter: 2
        }
    );
    assert_eq!(control.audio_track(), 3);
    control.install_audio(4).unwrap();
}

#[test]
fn video_metadata_transports_caption_snapshot_with_the_same_frame_id() {
    use dvd_p4_mpeg2::{
        AspectRatio, DecodeLimits, FrameRate, IntraQuantizerMatrix, NonIntraQuantizerMatrix,
        SequenceParameters, StreamPosition,
    };
    let layout = FrameLayout::for_sequence(
        SequenceParameters {
            position: StreamPosition::byte(0),
            width: 16,
            height: 16,
            bit_rate_value: 1,
            vbv_buffer_size_value: 1,
            intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
            non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
            aspect_ratio: AspectRatio::Ratio4By3,
            progressive_sequence: true,
            frame_rate: FrameRate::Fps25,
            frame_rate_extension_n: 0,
            frame_rate_extension_d: 0,
            low_delay: false,
        },
        DecodeLimits::default(),
    )
    .unwrap();
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    peer.video_credit = 1;
    let metadata = VideoFrame {
        epoch: 1,
        pts_90khz: 0,
        duration_90khz: 3600,
        data_len: 384,
        picture_flags: VideoFrame::HAS_DVD_OVERLAY | VideoFrame::FORCED_DVD_OVERLAY,
    };
    let mut screens = [[dvd_p4_cea608::Cell::EMPTY; 480]; 4];
    screens[0][0].glyph = 'H';
    peer.send_video(
        metadata,
        layout,
        &vec![128; layout.allocation_len()],
        Some(&screens),
        Some(&overlay_pixels((16, 16), &[255; 16 * 16 * 4])),
        None,
    )
    .unwrap();
    let mut wire = Cursor::new(std::mem::take(&mut peer.link.output));
    let header = read_frame(&mut wire).unwrap();
    assert_eq!(header.header.kind, FrameKind::VideoFrame);
    assert_eq!(header.payload.len(), 32 + 11520);
    assert_eq!(&header.payload[24..32], &[0, 0, 0, 0, 16, 0, 16, 0]);
    assert_eq!(&header.payload[32..38], &[b'H', 0, 0, 0, 0, 0]);
    let data = read_frame(&mut wire).unwrap();
    assert_eq!(data.header.kind, FrameKind::VideoData);
    assert_eq!(data.header.id, header.header.id);
    assert_eq!(data.header.flags, FLAG_END);
    let overlay = read_frame(&mut wire).unwrap();
    assert_eq!(overlay.header.kind, FrameKind::OverlayData);
    assert_eq!(overlay.header.id, header.header.id);
    assert_eq!(overlay.header.flags, FLAG_END);
    assert_eq!(&overlay.payload[..4], &[0; 4]);
    assert_eq!(&overlay.payload[4..], &[255; 16 * 16 * 4]);
    assert_eq!(peer.video_credit, 0);

    let mut sparse = [0; 16 * 16 * 4];
    sparse[200..212].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    sparse[264..276].copy_from_slice(&[13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24]);
    peer.video_credit = 1;
    peer.send_video(
        metadata,
        layout,
        &vec![128; layout.allocation_len()],
        None,
        Some(&overlay_pixels((16, 16), &sparse)),
        None,
    )
    .unwrap();
    let mut wire = Cursor::new(std::mem::take(&mut peer.link.output));
    let header = read_frame(&mut wire).unwrap();
    assert_eq!(&header.payload[24..], &[2, 0, 3, 0, 3, 0, 2, 0]);
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::VideoData
    );
    let overlay = read_frame(&mut wire).unwrap();
    assert_eq!(overlay.header.flags, FLAG_END);
    assert_eq!(&overlay.payload[4..], &(1..=24).collect::<Vec<u8>>());
    assert_eq!(wire.position() as usize, wire.get_ref().len());

    peer.overlay_reuse = true;
    peer.overlay_generation = Some(7);
    peer.video_credit = 1;
    peer.send_video(
        metadata,
        layout,
        &vec![128; layout.allocation_len()],
        None,
        Some(&overlay_pixels((16, 16), &sparse)),
        Some(7),
    )
    .unwrap();
    let mut wire = Cursor::new(std::mem::take(&mut peer.link.output));
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::VideoFrame
    );
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::VideoData
    );
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::OverlayReuse
    );

    let refresh = IncomingFrame {
        header: FrameHeader {
            kind: FrameKind::OverlayRefresh,
            flags: FLAG_END,
            id: 0,
            payload_len: 4,
        },
        payload: 1_u32.to_le_bytes().to_vec(),
    };
    assert!(peer.accept_async(&refresh).unwrap());
    peer.video_credit = 1;
    peer.send_video(
        metadata,
        layout,
        &vec![128; layout.allocation_len()],
        None,
        Some(&overlay_pixels((16, 16), &sparse)),
        Some(7),
    )
    .unwrap();
    let mut wire = Cursor::new(std::mem::take(&mut peer.link.output));
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::VideoFrame
    );
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::VideoData
    );
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::OverlayData
    );

    peer.video_credit = 1;
    peer.send_video(
        metadata,
        layout,
        &vec![128; layout.allocation_len()],
        None,
        Some(&overlay_pixels((16, 16), &[0; 16 * 16 * 4])),
        None,
    )
    .unwrap();
    let mut wire = Cursor::new(std::mem::take(&mut peer.link.output));
    let header = read_frame(&mut wire).unwrap();
    assert_eq!(header.payload.len(), 24);
    assert_eq!(
        VideoFrame::decode(&header.payload).unwrap().picture_flags,
        0
    );
    assert_eq!(
        read_frame(&mut wire).unwrap().header.kind,
        FrameKind::VideoData
    );
    assert_eq!(wire.position() as usize, wire.get_ref().len());
    // Empty canvases also carry a generation. A new generation must replace
    // either empty or visible bounds, and unversioned canvases always rescan.
    for (generation, visible, reused) in [
        (Some(8), false, false),
        (Some(8), false, false),
        (Some(9), true, false),
        (Some(9), true, true),
        (Some(10), false, false),
        (None, true, false),
        (None, false, false),
    ] {
        let canvas = if visible { &sparse } else { &[0; 16 * 16 * 4] };
        peer.video_credit = 1;
        peer.send_video(
            metadata,
            layout,
            &vec![128; layout.allocation_len()],
            None,
            Some(&overlay_pixels((16, 16), canvas)),
            generation,
        )
        .unwrap();
        assert_eq!(peer.overlay_generation, generation);
        assert_eq!(peer.overlay_rectangle.is_some(), visible);
        let mut wire = Cursor::new(std::mem::take(&mut peer.link.output));
        let header = read_frame(&mut wire).unwrap();
        let sent = VideoFrame::decode(&header.payload[..VideoFrame::LEN]).unwrap();
        assert_eq!(
            sent.picture_flags & VideoFrame::HAS_DVD_OVERLAY != 0,
            visible
        );
        assert_eq!(
            read_frame(&mut wire).unwrap().header.kind,
            FrameKind::VideoData
        );
        if visible {
            assert_eq!(
                read_frame(&mut wire).unwrap().header.kind,
                if reused {
                    FrameKind::OverlayReuse
                } else {
                    FrameKind::OverlayData
                }
            );
        }
        assert_eq!(wire.position() as usize, wire.get_ref().len());
    }
}

#[test]
fn failed_route_setup_releases_decoder_start_wait() {
    let (completed, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let peer = RemoteMmcTransport::new(MemoryLink::default());
        completed
            .send(run_session(PlaybackSession::new(
                peer,
                PlaybackControl::new(ChapterSelection::BEGINNING),
            )))
            .unwrap();
    });
    let failure = result
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert!(matches!(
        failure,
        Err(SessionFailure::Link(RemoteError::Io(_)))
    ));
    worker.join().unwrap();
}

#[test]
fn seek_request_acknowledges_resolved_target_after_new_epoch() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    peer.control.set_paused(true).unwrap();
    let mut request = vec![
        b'D', b'4', b'A', b'V', 0x56, 0, 1, 0, 1, 0, 0, 0, 16, 0, 0, 0,
    ];
    request.extend([1, 0, 0, 0, 0, 0, 0, 0, 0x81, 0xfc, 0x0a, 0, 0, 0, 0, 0]);
    peer.link.input = Cursor::new(request.clone());
    let frame = read_frame(&mut peer.link).unwrap();
    peer.accept_async(&frame).unwrap();
    assert!(peer.control.restart_pending());
    assert!(peer.link.output.is_empty());
    assert!(peer.accept_async(&frame).is_err());
    assert_eq!(peer.control.take_restart().unwrap().token, 1);
    peer.control.resolve_time(720_000).unwrap();
    peer.audio_epoch = Some(2);
    peer.video_epoch = Some(2);
    peer.control.commit_epoch(2).unwrap();
    let token = peer.control.take_acknowledgement();
    ControlBackend::report_selection(&mut peer, token, true).unwrap();
    let mut output = Cursor::new(std::mem::take(&mut peer.link.output));
    for kind in [
        FrameKind::SelectionResult,
        FrameKind::AudioSelectionResult,
        FrameKind::SubtitleSelectionResult,
        FrameKind::PauseState,
        FrameKind::OverlayState,
    ] {
        let frame = read_frame(&mut output).unwrap();
        assert_eq!(frame.header.kind, kind);
        assert_eq!(frame.header.id, 0);
    }
    let result = read_frame(&mut output).unwrap();
    assert_eq!(result.header.kind, FrameKind::SeekResult);
    assert_eq!(result.header.id, 1);
    assert_eq!(
        &result.payload[..],
        &[2, 0, 0, 0, 0, 0, 0, 0, 0x80, 0xfc, 0x0a, 0, 0, 0, 0, 0]
    );
    assert!(peer.control.paused());
    // A fresh id with the previous epoch must still fail.
    request[8] = 2;
    peer.link.input = Cursor::new(request);
    let stale = read_frame(&mut peer.link).unwrap();
    assert!(peer.accept_async(&stale).is_err());
}

#[test]
fn rendered_clock_selects_audio_restart_position_through_adapter() {
    use dvd_p4_player_core::presentation::{AudioData, SampleFormat};
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    peer.control.install_audio(5).unwrap();
    peer.control.configure_output_clock(AudioConfig {
        epoch: 1,
        sample_rate: 48_000,
        channels: 2,
        format: SampleFormat::Signed16LittleEndian,
    });
    let samples = vec![0; 48_000 * 4];
    peer.control
        .record_output_audio(&AudioData {
            epoch: 1,
            pts_90khz: 90_000,
            first_sample: 0,
            frames: 48_000,
            samples_le: &samples,
        })
        .unwrap();
    let clock = Clock {
        epoch: 1,
        sample_rate: 48_000,
        rendered_frames: 12_000,
        monotonic_ns: 1,
        queued_frames: 36_000,
        underruns: 0,
    };
    let incoming = IncomingFrame {
        header: FrameHeader {
            kind: FrameKind::Clock,
            flags: FLAG_END,
            id: 0,
            payload_len: Clock::LEN as u32,
        },
        payload: clock.encode().to_vec(),
    };
    peer.accept_async(&incoming).unwrap();
    assert!(OutputBackend::audio_reserve(&peer).is_some());
    peer.link.input = Cursor::new(vec![
        b'D', b'4', b'A', b'V', 0x54, 0, 1, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0,
    ]);
    let request = read_frame(&mut peer.link).unwrap();
    peer.accept_async(&request).unwrap();
    assert!(peer.link.output.is_empty());
    peer.control.take_restart().unwrap();
    assert_eq!(peer.control.resume_tick(), Some(900_000));
    assert_eq!(peer.control.audio_track(), 3);
    peer.configure_audio(AudioConfig {
        epoch: 2,
        sample_rate: 44_100,
        channels: 2,
        format: SampleFormat::Signed16LittleEndian,
    })
    .unwrap();
    assert_eq!(OutputBackend::audio_reserve(&peer), None);
    peer.audio_reserve = Some(AudioReserve::observe(None, clock, Instant::now()));
    peer.configure_silent(3).unwrap();
    assert_eq!(OutputBackend::audio_reserve(&peer), None);
}

#[test]
fn subtitle_requests_reject_unmapped_tracks_and_report_new_epoch() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    peer.control.install_subtitles(0x8000_0001);
    for (id, track) in [(1, 2), (2, 32)] {
        peer.link.input = Cursor::new(vec![
            b'D', b'4', b'A', b'V', 0x58, 0, 1, 0, id, 0, 0, 0, 2, 0, 0, 0, track, 0,
        ]);
        let request = read_frame(&mut peer.link).unwrap();
        peer.accept_async(&request).unwrap();
        if track == 2 {
            let mut output = Cursor::new(std::mem::take(&mut peer.link.output));
            let result = read_frame(&mut output).unwrap();
            assert_eq!(result.header.kind, FrameKind::SubtitleSelectionResult);
            assert_eq!(result.header.id, 1);
            assert_eq!(
                result.payload,
                [1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 128, 0, 0, 0, 0]
            );
            assert!(!peer.control.restart_pending());
        } else {
            assert!(peer.link.output.is_empty());
            assert!(peer.control.restart_pending());
        }
    }
    peer.control.take_restart().unwrap();
    peer.audio_epoch = Some(2);
    peer.video_epoch = Some(2);
    peer.control.commit_epoch(2).unwrap();
    let token = peer.control.take_acknowledgement();
    ControlBackend::report_selection(&mut peer, token, true).unwrap();
    let mut output = Cursor::new(std::mem::take(&mut peer.link.output));
    for _ in 0..2 {
        assert_eq!(read_frame(&mut output).unwrap().header.id, 0);
    }
    let result = read_frame(&mut output).unwrap();
    assert_eq!(result.header.kind, FrameKind::SubtitleSelectionResult);
    assert_eq!(result.header.id, 2);
    assert_eq!(
        SubtitleSelectionResult::decode(&result.payload).unwrap(),
        SubtitleSelectionResult {
            epoch: 2,
            track: 32,
            available: 0x8000_0001,
            applied: true,
        }
    );
}

#[test]
fn engine_owned_state_survives_adapter_operations_and_restart() {
    let (mut remote, control) = ready();
    let mut input = pause_request(1, 1, 1);
    // Independent chapter-2 request followed by resume in the next epoch.
    input.extend_from_slice(&[
        b'D', b'4', b'A', b'V', 0x50, 0, 1, 0, 2, 0, 0, 0, 4, 0, 0, 0, 1, 0, 2, 0,
    ]);
    input.extend_from_slice(&pause_request(3, 2, 0));
    remote.link.input = Cursor::new(input);
    let mut session = PlaybackSession::new(remote, control);
    session.receive_async().unwrap();
    assert!(session.control().paused());
    assert!(matches!(
        session.receive_async(),
        Err(RemoteError::SelectionChanged)
    ));
    assert_eq!(session.control_mut().take_restart().unwrap().token, 2);
    assert_eq!(session.control().selection().chapter, 2);
    assert!(session.control().paused());
    session.control_mut().install_route(&[true, true]).unwrap();
    session
        .configure_audio(AudioConfig {
            epoch: 2,
            sample_rate: 48_000,
            channels: 2,
            format: dvd_p4_player_core::presentation::SampleFormat::Signed16LittleEndian,
        })
        .unwrap();
    session
        .configure_video(VideoConfig {
            epoch: 2,
            width: 720,
            height: 480,
            pixel_format: dvd_p4_player_core::presentation::PixelFormat::Yuv420Planar,
            range: dvd_p4_player_core::presentation::VideoRange::Limited,
            matrix: dvd_p4_player_core::presentation::ColourMatrix::Bt601,
            frame_rate_num: 30000,
            frame_rate_den: 1001,
            display_aspect_num: 16,
            display_aspect_den: 9,
        })
        .unwrap();
    session.control_mut().commit_epoch(2).unwrap();
    let token = session.control_mut().take_acknowledgement();
    session.report_selection(token, true).unwrap();
    session
        .finish_audio(dvd_p4_player_core::presentation::AudioEnd {
            epoch: 2,
            end_sample: 0,
        })
        .unwrap();
    // Finish borrows the same state and must process resume before END_STREAM.
    session.finish().unwrap();
    assert!(!session.control().paused());
    assert_eq!(session.control().result(true).unwrap().epoch, 2);
    assert_eq!(session.control().selection().chapter, 2);
}

#[test]
fn silent_position_crosses_wire_and_freezes_track_restart_target() {
    let (mut remote, mut control) = ready();
    control.install_audio(5).unwrap();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    // Independent wire fixture: epoch 1, PTS 90000, monotonic time 100 ns.
    let mut bytes = vec![
        b'D', b'4', b'A', b'V', 0x43, 0, 1, 0, 0, 0, 0, 0, 20, 0, 0, 0, 1, 0, 0, 0, 0x90, 0x5f, 1,
        0, 0, 0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0,
    ];
    peer.link.input = Cursor::new(bytes.clone());
    let frame = read_frame(&mut peer.link).unwrap();
    assert!(peer.accept_async(&frame).unwrap());
    peer.control.request_audio(1, 3).unwrap();
    bytes[20] = 0x91;
    bytes[28] = 101;
    peer.link.input = Cursor::new(bytes.clone());
    let frame = read_frame(&mut peer.link).unwrap();
    assert!(peer.accept_async(&frame).unwrap());
    bytes[28] = 99;
    peer.link.input = Cursor::new(bytes);
    let frame = read_frame(&mut peer.link).unwrap();
    assert!(peer.accept_async(&frame).is_err());
    peer.control.take_restart().unwrap();
    assert_eq!(peer.control.resume_tick(), Some(720_000));
}

#[test]
fn silent_setup_clears_audio_credit_and_advances_the_adapter_epoch() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    peer.audio_credit = 100;
    peer.configure_silent(2).unwrap();
    assert_eq!(peer.audio_epoch, Some(2));
    assert_eq!(peer.audio_capacity(), 0);
    assert_eq!(peer.link.output[4], 0x20);
    assert_eq!(
        &peer.link.output[16..],
        &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert!(peer.configure_silent(2).is_err());
}

#[test]
fn audio_completion_has_literal_epoch_and_final_sample_bytes() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    peer.finish_audio(dvd_p4_player_core::presentation::AudioEnd {
        epoch: 1,
        end_sample: 48_000,
    })
    .unwrap();
    assert_eq!(
        peer.link.output,
        vec![
            b'D', b'4', b'A', b'V', 0x22, 0, 1, 0, 0, 0, 0, 0, 12, 0, 0, 0, 1, 0, 0, 0, 0x80, 0xbb,
            0, 0, 0, 0, 0, 0
        ]
    );
}

#[test]
fn overlay_preferences_cross_adapter_and_survive_restart() {
    let (mut remote, mut control) = ready();
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    let request = vec![
        b'D', b'4', b'A', b'V', 0x5a, 0, 1, 0, 1, 0, 0, 0, 8, 0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0,
    ];
    peer.link.input = Cursor::new(request.clone());
    let command = read_frame(&mut peer.link).unwrap();
    assert!(peer.accept_async(&command).unwrap());
    assert_eq!(peer.control.caption_channel().number(), 3);
    assert!(!peer.control.subtitles_enabled());
    let mut expected = request.clone();
    expected[4] = 0x5b;
    assert_eq!(peer.link.output, expected);
    peer.link.output.clear();
    assert!(peer.accept_async(&command).is_err());
    let mut stale = request;
    stale[8] = 2;
    stale[16] = 2;
    stale[20] = 0;
    stale[21] = 1;
    peer.link.input = Cursor::new(stale);
    let command = read_frame(&mut peer.link).unwrap();
    assert!(peer.accept_async(&command).is_err());
    assert_eq!(peer.control.caption_channel().number(), 3);
    assert!(!peer.control.subtitles_enabled());
    peer.control.request(2, PlayerCommand::Seek(0)).unwrap();
    peer.control.take_restart().unwrap();
    peer.control.resolve_time(0).unwrap();
    peer.control.commit_epoch(2).unwrap();
    peer.video_epoch = Some(2);
    peer.audio_epoch = Some(2);
    peer.report_overlay(0).unwrap();
    let frame = read_frame(&mut Cursor::new(&peer.link.output)).unwrap();
    assert_eq!(frame.header.kind, FrameKind::OverlayState);
    assert_eq!(frame.header.id, 0);
    assert_eq!(frame.payload, [2, 0, 0, 0, 3, 0, 0, 0]);
}

#[test]
fn natural_handoff_waits_for_video_release_and_audio_device_drain() {
    let (mut remote, _) = ready();
    remote.audio_window = 48_000;
    remote.video_window = 35;
    remote.audio_credit = 48_000;
    remote.video_credit = 35;
    // A silent route needs no audio clock.
    assert!(SessionAdapter::output_drained(&remote));
    remote.video_credit -= 1;
    assert!(!SessionAdapter::output_drained(&remote));
    remote.video_credit += 1;
    remote.audio_config = Some(AudioConfig {
        epoch: 1,
        sample_rate: 48_000,
        channels: 2,
        format: dvd_p4_companion_protocol::SampleFormat::Signed16LittleEndian,
    });
    assert!(!SessionAdapter::output_drained(&remote));
    remote.audio_end_sample = Some(0);
    assert!(SessionAdapter::output_drained(&remote));
    remote.audio_end_sample = Some(100);
    assert!(!SessionAdapter::output_drained(&remote));
    remote.last_clock = Some(Clock {
        epoch: 1,
        sample_rate: 48_000,
        rendered_frames: 99,
        monotonic_ns: 1_000_000_000,
        queued_frames: 0,
        underruns: 0,
    });
    // An older empty-queue observation cannot release a later audio tail.
    assert!(!SessionAdapter::output_drained(&remote));
    remote.last_clock.as_mut().unwrap().rendered_frames = 100;
    remote.last_clock.as_mut().unwrap().queued_frames = 1;
    assert!(!SessionAdapter::output_drained(&remote));
    remote.last_clock.as_mut().unwrap().queued_frames = 0;
    assert!(SessionAdapter::output_drained(&remote));
    remote.audio_credit -= 1;
    assert!(!SessionAdapter::output_drained(&remote));
}

#[test]
fn session_end_waits_for_the_last_video_credit() {
    let (mut remote, mut control) = ready();
    remote.video_window = 1;
    let mut incoming = MemoryLink::default();
    let credit = Credit {
        stream: CreditStream::Video,
        epoch: 1,
        units: 1,
    }
    .encode();
    write_frame(
        &mut incoming,
        FrameHeader {
            kind: FrameKind::Credit,
            flags: FLAG_END,
            id: 0,
            payload_len: credit.len() as u32,
        },
        &credit,
    )
    .unwrap();
    remote.link.input = Cursor::new(incoming.output);
    RemotePorts {
        remote: &mut remote,
        control: &mut control,
    }
    .finish()
    .unwrap();
    assert_eq!(remote.video_credit, 1);
    assert_eq!(
        remote.link.input.position() as usize,
        remote.link.input.get_ref().len()
    );
    let end = read_frame(&mut Cursor::new(remote.link.output)).unwrap();
    assert_eq!(end.header.kind, FrameKind::EndStream);
}

#[test]
fn pcm_reserve_uses_sample_rate_and_ages_delayed_clock_reports() {
    let start = Instant::now();
    for rate in [44_100, 48_000, 96_000] {
        let mut clock = Clock {
            epoch: 1,
            sample_rate: rate,
            rendered_frames: 0,
            monotonic_ns: 1_000_000_000,
            queued_frames: rate / 10,
            underruns: 0,
        };
        let initial = AudioReserve::observe(None, clock, start);
        assert_eq!(initial.remaining(start), Duration::from_millis(100));
        assert_eq!(
            initial.remaining(start + Duration::from_millis(36)),
            Duration::from_millis(64)
        );
        assert_eq!(
            initial.remaining(start + Duration::from_secs(1)),
            Duration::ZERO
        );
        // A report generated 10 ms later spends 60 ms longer in transit.
        clock.monotonic_ns += 10_000_000;
        let delayed =
            AudioReserve::observe(Some(initial), clock, start + Duration::from_millis(70));
        assert_eq!(
            delayed.remaining(start + Duration::from_millis(70)),
            Duration::from_millis(40)
        );
        let duplicate =
            AudioReserve::observe(Some(delayed), clock, start + Duration::from_millis(100));
        assert_eq!(
            duplicate.remaining(start + Duration::from_millis(100)),
            Duration::from_millis(10)
        );
        // A fresher path reduces the estimated transport offset.
        clock.monotonic_ns += 100_000_000;
        let fresh =
            AudioReserve::observe(Some(duplicate), clock, start + Duration::from_millis(105));
        assert_eq!(
            fresh.remaining(start + Duration::from_millis(105)),
            Duration::from_millis(100)
        );
    }
}

#[test]
fn mmc_chunk_service_preserves_response_state_while_audio_is_sent() {
    let (mut remote, mut control) = ready();
    let config = AudioConfig {
        epoch: 1,
        sample_rate: 48_000,
        channels: 2,
        format: dvd_p4_player_core::presentation::SampleFormat::Signed16LittleEndian,
    };
    remote.audio_config = Some(config);
    remote.audio_credit = 1;
    let mut input = Vec::new();
    for (offset, value) in [(0_u32, 0x31), (2, 0x52)] {
        let mut payload = offset.to_le_bytes().to_vec();
        payload.extend_from_slice(&[value; 2]);
        write_frame(
            &mut input,
            FrameHeader {
                kind: FrameKind::MmcData,
                flags: if offset == 2 { FLAG_END } else { 0 },
                id: 7,
                payload_len: 6,
            },
            &payload,
        )
        .unwrap();
    }
    let completion = MmcCompletion {
        scsi_status: 0,
        host_status: 0,
        driver_status: 0,
        residual: 0,
        duration_ms: 0,
        sense: dvd_p4_mmc::SenseData::EMPTY,
    };
    let mut payload = [0; 128];
    let length =
        dvd_p4_companion_protocol::encode_mmc_completion(&completion, &mut payload).unwrap();
    write_frame(
        &mut input,
        FrameHeader {
            kind: FrameKind::MmcComplete,
            flags: FLAG_END,
            id: 7,
            payload_len: length as u32,
        },
        &payload[..length],
    )
    .unwrap();
    remote.link.input = Cursor::new(input);
    let mut peer = RemotePorts {
        remote: &mut remote,
        control: &mut control,
    };
    let request = MmcRequest::new(
        dvd_p4_mmc::commands::read_12(10, 1),
        DataDirection::FromDrive,
        4,
        1000,
    );
    let mut data = [0; 4];
    let mut progress = MmcReadProgress::default();
    assert!(
        peer.advance_mmc(7, request, &mut data, &mut progress)
            .unwrap()
            .is_none()
    );
    assert_eq!(progress.received, 2);
    peer.send_audio(0, 0, &[0; 4]).unwrap();
    assert!(
        peer.advance_mmc(7, request, &mut data, &mut progress)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        peer.advance_mmc(7, request, &mut data, &mut progress)
            .unwrap(),
        Some(completion)
    );
    assert_eq!(data, [0x31, 0x31, 0x52, 0x52]);
    // A resumed reader still rejects any data after an END chunk.
    peer.link.input.set_position(0);
    assert!(
        peer.advance_mmc(7, request, &mut data, &mut progress)
            .is_err()
    );
}

/// Models a USB packet boundary at every possible byte, including headers,
/// MMC offsets, data and async control payloads. Blocking reads are forbidden.
struct FragmentedLink {
    input: Cursor<Vec<u8>>,
    available: usize,
    pending: bool,
    disconnected: bool,
    output: Vec<u8>,
}
impl Read for FragmentedLink {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("MMC progress must not use a blocking read")
    }
}
impl ReceiveLink for FragmentedLink {
    fn read_available(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let left = self
            .available
            .saturating_sub(self.input.position() as usize);
        if left == 0 {
            self.pending = true;
            return Err(if self.disconnected {
                io::ErrorKind::NotConnected
            } else {
                io::ErrorKind::WouldBlock
            }
            .into());
        }
        // Short reads must not restart a header, offset or destination slice.
        let length = left.min(dst.len()).min(3);
        self.input.read(&mut dst[..length])
    }
}
impl Write for FragmentedLink {
    fn write(&mut self, src: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(src);
        Ok(src.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn mmc_receive_resumes_at_every_byte_boundary_and_allows_audio() {
    let mut wire = Vec::new();
    let credit = Credit {
        epoch: 1,
        stream: CreditStream::Audio,
        units: 1,
    };
    write_frame(
        &mut wire,
        FrameHeader {
            kind: FrameKind::Credit,
            flags: FLAG_END,
            id: 0,
            payload_len: Credit::LEN as u32,
        },
        &credit.encode(),
    )
    .unwrap();
    let mut payload = 0_u32.to_le_bytes().to_vec();
    payload.extend_from_slice(&[0x31, 0x52, 0x73, 0x94]);
    write_frame(
        &mut wire,
        FrameHeader {
            kind: FrameKind::MmcData,
            flags: FLAG_END,
            id: 7,
            payload_len: 8,
        },
        &payload,
    )
    .unwrap();
    let completion = MmcCompletion {
        scsi_status: 0,
        host_status: 0,
        driver_status: 0,
        residual: 0,
        duration_ms: 0,
        sense: dvd_p4_mmc::SenseData::EMPTY,
    };
    let mut payload = [0; 128];
    let length =
        dvd_p4_companion_protocol::encode_mmc_completion(&completion, &mut payload).unwrap();
    write_frame(
        &mut wire,
        FrameHeader {
            kind: FrameKind::MmcComplete,
            flags: FLAG_END,
            id: 7,
            payload_len: length as u32,
        },
        &payload[..length],
    )
    .unwrap();
    let request = MmcRequest::new(
        dvd_p4_mmc::commands::read_12(10, 1),
        DataDirection::FromDrive,
        4,
        1000,
    );
    for split in 0..wire.len() {
        let link = FragmentedLink {
            input: Cursor::new(wire.clone()),
            available: split,
            pending: false,
            disconnected: false,
            output: Vec::new(),
        };
        let mut remote = RemoteMmcTransport::new(link);
        remote.audio_epoch = Some(1);
        remote.audio_credit = 1;
        remote.audio_window = 2;
        remote.audio_config = Some(AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: dvd_p4_player_core::presentation::SampleFormat::Signed16LittleEndian,
        });
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        let mut peer = RemotePorts {
            remote: &mut remote,
            control: &mut control,
        };
        let mut data = [0; 4];
        let mut progress = MmcReadProgress::default();
        while !peer.link.pending {
            assert_eq!(
                peer.advance_mmc(7, request, &mut data, &mut progress)
                    .unwrap(),
                None
            );
        }
        // The partial receive is retained while independent output is serviced.
        peer.send_audio(0, 0, &[0; 4]).unwrap();
        assert!(!peer.link.output.is_empty());
        peer.link.available = wire.len();
        let mut done = None;
        for _ in 0..4 {
            done = peer
                .advance_mmc(7, request, &mut data, &mut progress)
                .unwrap();
            if done.is_some() {
                break;
            }
        }
        assert_eq!(done, Some(completion), "split {split}");
        assert_eq!(data, [0x31, 0x52, 0x73, 0x94]);
        assert_eq!(progress.received, 4);
        assert_eq!(peer.audio_credit, 1);
        assert!(peer.mmc_receive.header.is_none());
    }
}

#[test]
fn mmc_receive_reports_disconnect_with_partial_header_or_payload() {
    let mut wire = Vec::new();
    let mut payload = 0_u32.to_le_bytes().to_vec();
    payload.extend_from_slice(&[0x31; 4]);
    write_frame(
        &mut wire,
        FrameHeader {
            kind: FrameKind::MmcData,
            flags: FLAG_END,
            id: 7,
            payload_len: 8,
        },
        &payload,
    )
    .unwrap();
    for split in [0, 5, HEADER_LEN + 2, HEADER_LEN + 6] {
        let mut remote = RemoteMmcTransport::new(FragmentedLink {
            input: Cursor::new(wire.clone()),
            available: split,
            pending: false,
            disconnected: false,
            output: Vec::new(),
        });
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        let mut peer = RemotePorts {
            remote: &mut remote,
            control: &mut control,
        };
        let request = MmcRequest::new(
            dvd_p4_mmc::commands::read_12(10, 1),
            DataDirection::FromDrive,
            4,
            1000,
        );
        let mut progress = MmcReadProgress::default();
        let mut data = [0; 4];
        assert_eq!(
            peer.advance_mmc(7, request, &mut data, &mut progress)
                .unwrap(),
            None
        );
        peer.link.disconnected = true;
        assert!(
            matches!(peer.advance_mmc(7, request, &mut data, &mut progress),
            Err(RemoteError::Io(error)) if error.kind() == io::ErrorKind::NotConnected)
        );
        assert_eq!(progress.received, 0);
    }
}
