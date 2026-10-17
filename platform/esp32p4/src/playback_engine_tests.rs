use super::*;

#[test]
fn css_failures_stop_the_session_instead_of_retrying_media() {
    for error in [
        MmcDeviceError::CssResponse,
        MmcDeviceError::CssAuthentication,
        MmcDeviceError::CssRegion,
        MmcDeviceError::CssProtection,
        MmcDeviceError::CssDiscKey,
        MmcDeviceError::CssKey(dvd_p4_css::KeyError::Missing { lba: 17 }),
    ] {
        let failure = device_failure("VOB read", error);
        assert!(matches!(failure, SessionFailure::Protection(_)));
        assert!(failure.to_string().contains("CSS"));
    }
}

#[test]
fn interleaved_reader_starts_one_unit_at_a_time_and_preserves_repeated_cells() {
    let fixture = include_bytes!("../../../testdata/generated/nav/angle1.bin");
    let cell = Cell {
        category: 0x5c00,
        still_seconds: 0,
        command: 0,
        first_sector: dvd_p4_dvd_ifo::VobSector(10),
        last_vobu_start: dvd_p4_dvd_ifo::VobSector(24),
        last_sector: dvd_p4_dvd_ifo::VobSector(25),
        vob_id: 2,
        cell_id: 1,
    };
    let cells = [cell, cell];
    let mut vobs = [None; 9];
    vobs[0] = Some(UdfFile {
        first_lba: dvd_p4_udf::DiscLba(100),
        information_length: fixture.len() as u64,
        extent_length: fixture.len() as u32,
        file_type: 5,
    });
    let mut reader = VobReader::new(&vobs, &cells, None, SubtitleRoute::default()).unwrap();
    let mut cache = dvd_p4_playback::angle::Cache::new();
    let mut reads = Vec::new();
    let first = reader
        .next(&mut cache, |sector, dst| {
            reads.push(sector);
            dst.copy_from_slice(&fixture[sector as usize * 2048..(sector as usize + 1) * 2048]);
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert_eq!((first.2, first.3, reader.cell), (10, 4, 0));
    assert_eq!(reads, [10, 12]);
    for expected in [(20, 2, 0), (24, 2, 0), (10, 4, 1), (20, 2, 1), (24, 2, 1)] {
        let part = reader
            .next(&mut cache, |sector, dst| {
                assert!(
                    sector == 20 || sector == 24,
                    "repeated units must use cache"
                );
                dst.copy_from_slice(&fixture[sector as usize * 2048..(sector as usize + 1) * 2048]);
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert_eq!((part.2, part.3, reader.cell), expected);
    }
    assert!(
        reader
            .next(&mut cache, |_, _| panic!("route complete"))
            .unwrap()
            .is_none()
    );
    reader.start_at(20).unwrap();
    let anchored = reader
        .next(&mut cache, |_, _| panic!("cached anchor"))
        .unwrap()
        .unwrap();
    assert_eq!((anchored.2, anchored.3), (20, 2));
}

#[test]
fn unsupported_navigation_holds_the_session_but_other_errors_remain_errors() {
    use dvd_p4_playback::navigation::{Position, UnsupportedNavigation};
    for completed in [false, true] {
        let error = UnsupportedNavigation {
            feature: "angle selection (SetSTN)",
            position: Position {
                domain: Domain::Manager,
                pgc: 1,
                first_cell: 1,
                title: 1,
                chapter: 1,
            },
            line: Some(1),
        };
        assert!(matches!(
            navigation_step(Err(Box::new(error)), completed),
            Ok(NavigationStep::Stay { unsupported: true })
        ));
    }
    assert!(matches!(
        navigation_step(Ok(None), false),
        Ok(NavigationStep::Stay { unsupported: false })
    ));
    assert!(matches!(
        navigation_step(Ok(None), true),
        Ok(NavigationStep::Finished)
    ));
    assert!(matches!(
        navigation_step(Err("invalid DVD reference".into()), false),
        Err(SessionFailure::Selection(_))
    ));
}

// Independently packed PES header from ISO/IEC 13818-1:2000, 2.4.3.6.
// The manual MPEG-2 fixture and expected pixel values are recorded in
// testdata/mpeg2_catalog.rs (intra-16x16-gray). No production encoder is used.
fn gray_program_stream() -> Vec<u8> {
    let hex = include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex");
    let digits: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    let video: Vec<u8> = digits
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    let length = u16::try_from(video.len() + 8).unwrap().to_be_bytes();
    let mut bytes = vec![
        0, 0, 1, 0xe0, length[0], length[1], 0x80, 0x80, 5, 0x21, 0, 1, 0, 1,
    ];
    bytes.extend(video);
    // One independently specified 80-frame LPCM audio unit, 48 kHz stereo.
    // Header interpretation and pointer origin: docs/DVD_FORMATS.md, LPCM.
    bytes.extend([0, 0, 1, 0xbd, 1, 0x4f, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1]);
    bytes.extend([0xa0, 1, 0, 4, 0, 1, 0x80]);
    bytes.extend([0; 320]);
    bytes
}

// Independent fixture composition from H.262 (02/2000), 6.2.3 and 6.1.1.11.
// Keep the generated I and backward-only B syntax; change temporal_reference
// to coded I2 B0 B1. Only I2 carries PES PTS. All three pictures are gray.
fn leading_b_startup_stream(nav_pts: u32, first_b_pts: Option<u64>) -> Vec<u8> {
    let bytes: Vec<u8> =
        include_str!("../../../testdata/generated/streams/progressive-b-16x16-ibbp.hex")
            .split_ascii_whitespace()
            .map(|s| u8::from_str_radix(s, 16).unwrap())
            .collect();
    let pictures: Vec<_> = bytes
        .windows(4)
        .enumerate()
        .filter_map(|(i, b)| (b == [0, 0, 1, 0]).then_some(i))
        .collect();
    let mut intra = bytes[..pictures[1]].to_vec();
    intra[pictures[0] + 5] |= 0x80; // I temporal_reference = 2.
    // H.262 6.2.2.6: zero time code, marker bit, closed_gop, no broken_link.
    intra.splice(pictures[0]..pictures[0], [0, 0, 1, 0xb8, 0, 8, 0, 0x40]);
    let mut backward = bytes[pictures[3]..bytes.len() - 4].to_vec();
    let mut ps = include_bytes!("../../../testdata/generated/nav/stills.bin")[..2048].to_vec();
    // Length-delimited padding before the two private_stream_2 NAV packets.
    ps[..6].copy_from_slice(&[0, 0, 1, 0xbe, 0, 32]);
    // DVDInfo PCI_GI 0x0c/0x10: VOBU presentation start/end.
    ps[0x39..0x3d].copy_from_slice(&nav_pts.to_be_bytes());
    ps[0x3d..0x41].copy_from_slice(&(nav_pts + 10_800).to_be_bytes());
    fn packet(ps: &mut Vec<u8>, payload: &[u8], pts: Option<u64>) {
        let length = u16::try_from(payload.len() + 3 + usize::from(pts.is_some()) * 5).unwrap();
        ps.extend([0, 0, 1, 0xe0]);
        ps.extend(length.to_be_bytes());
        ps.extend([
            0x80,
            if pts.is_some() { 0x80 } else { 0 },
            if pts.is_some() { 5 } else { 0 },
        ]);
        if let Some(pts) = pts {
            ps.extend([
                0x21 | (((pts >> 30) as u8 & 7) << 1),
                (pts >> 22) as u8,
                ((pts >> 15) as u8 & 0x7f) << 1 | 1,
                (pts >> 7) as u8,
                (pts as u8 & 0x7f) << 1 | 1,
            ]);
        }
        ps.extend(payload);
    }
    packet(&mut ps, &intra, Some(u64::from(nav_pts) + 7200));
    backward[5] &= 0x3f; // B temporal_reference = 0.
    packet(&mut ps, &backward, first_b_pts);
    backward[5] |= 0x40; // B temporal_reference = 1.
    backward.extend([0, 0, 1, 0xb7]);
    packet(&mut ps, &backward, None);
    ps
}

fn startup_frame_pts(
    batches: impl IntoIterator<Item = (Vec<u8>, bool)>,
) -> Result<Vec<u64>, SessionFailure> {
    let (sectors, input) = mpsc::sync_channel(32);
    let (commands, output) = mpsc::sync_channel(64);
    let (recycle, _) = mpsc::channel();
    let (_audio_recycle, audio_returned) = mpsc::channel();
    let mut source_offset = 0;
    for (bytes, gap) in batches {
        let mut buffer = PsramBuffer::try_allocate(bytes.len()).unwrap();
        buffer.as_mut().copy_from_slice(&bytes);
        sectors
            .send(SectorBatch {
                source_offset,
                navigation: None,
                subtitles: SubtitleRoute::default(),
                audio: None,
                buffer,
                len: bytes.len(),
                gap,
            })
            .unwrap();
        source_offset += bytes.len() as u64;
    }
    drop(sectors);
    decode_run(
        &input,
        &commands,
        &recycle,
        &audio_returned,
        true,
        None.into(),
    )?;
    drop(commands);
    Ok(output
        .into_iter()
        .filter_map(|event| match event {
            LinkCommand::Frame(frame) => {
                assert_eq!(frame.duration_90khz, 3600);
                assert!(frame.pooled.as_ref().iter().all(|&p| p == 128));
                Some(frame.pts_90khz)
            }
            _ => None,
        })
        .collect())
}

#[test]
fn nav_start_anchors_leading_b_pictures_without_replacing_explicit_pts() {
    for nav_pts in [90_000, 180_000] {
        for first_b_pts in [None, Some(u64::from(nav_pts) + 90)] {
            let ps = leading_b_startup_stream(nav_pts, first_b_pts);
            for split in [2048, ps.len()] {
                let frames =
                    startup_frame_pts(ps.chunks(split).map(|b| (b.to_vec(), false))).unwrap();
                let first = first_b_pts.unwrap_or(u64::from(nav_pts));
                assert_eq!(
                    frames,
                    [first, first + 3600, u64::from(nav_pts) + 7200],
                    "nav={nav_pts}, first={first_b_pts:?}, split={split}"
                );
            }
        }
    }
}

#[test]
fn startup_hint_follows_seek_sequence_and_is_cleared_on_read_gap() {
    let first = leading_b_startup_stream(90_000, None);
    let next = leading_b_startup_stream(180_000, None);
    // A seek discards this video PES because it has no sequence header. Its
    // NAV must not supply the start time for the later accepted sequence.
    let mut skipped = first[..2048].to_vec();
    skipped.extend([0, 0, 1, 0xe0, 0, 7, 0x80, 0, 0, 1, 2, 3, 4]);
    let pad = 2048 - 13 - 6;
    skipped.extend([0, 0, 1, 0xbe, (pad >> 8) as u8, pad as u8]);
    skipped.resize(4096, 0);
    skipped.extend_from_slice(&next);
    assert_eq!(
        startup_frame_pts([(skipped, false)]).unwrap(),
        [180_000, 183_600, 187_200]
    );
    assert_eq!(
        startup_frame_pts([(first.clone(), false), (vec![0; 2048], true), (next, false)]).unwrap(),
        [90_000, 93_600, 180_000, 183_600, 187_200]
    );
    // A new stream with no NAV and no initial PTS cannot reuse the old hint.
    let unanchored = leading_b_startup_stream(180_000, None)[2048..].to_vec();
    let after_gap = startup_frame_pts([(first, false), (vec![0; 2048], true), (unanchored, false)]);
    assert!(
        after_gap
            .unwrap_err()
            .to_string()
            .contains("MissingVideoAnchor")
    );
}

#[test]
fn continuous_title_reader_sends_clock_boundaries_without_menu_overlays() {
    let cells = [0, 0x0200].map(|category| Cell {
        category,
        still_seconds: 0,
        command: 0,
        first_sector: dvd_p4_dvd_ifo::VobSector(if category == 0 { 0 } else { 2 }),
        last_vobu_start: dvd_p4_dvd_ifo::VobSector(if category == 0 { 0 } else { 2 }),
        last_sector: dvd_p4_dvd_ifo::VobSector(if category == 0 { 1 } else { 3 }),
        vob_id: 1,
        cell_id: 1,
    });
    let mut vobs = [None; 9];
    vobs[0] = Some(UdfFile {
        first_lba: dvd_p4_udf::DiscLba(100),
        information_length: 8192,
        extent_length: 8192,
        file_type: 5,
    });
    let mut reader = VobReader::new(&vobs, &cells, None, SubtitleRoute::default()).unwrap();
    reader.continuous = true;
    let mut cache = dvd_p4_playback::angle::Cache::new();
    for (index, sector) in [0, 2].into_iter().enumerate() {
        let (_, _, _, blocks) = reader
            .next(&mut cache, |_, _| {
                panic!("ordinary cells need no NAV lookup")
            })
            .unwrap()
            .unwrap();
        let context = reader
            .navigation_read(blocks)
            .expect("title timing context");
        assert_eq!(context.sector, sector);
        assert_eq!(context.clock_reset, index != 0);
        assert!(reader.subtitles.navigation.is_none());
    }
}

#[test]
fn continuous_cells_keep_one_output_epoch_and_drain_leading_b_pictures() {
    for (origin, change_aspect) in [(90_000_u32, false), (0xffff_0000, false), (90_000, true)] {
        let (sectors, input) = mpsc::sync_channel(4);
        let (commands, output) = mpsc::sync_channel(64);
        let (recycle, _) = mpsc::channel();
        let (_audio_recycle, audio_returned) = mpsc::channel();
        for (index, pts) in [origin, 7_606].into_iter().enumerate() {
            let mut bytes = leading_b_startup_stream(pts, None);
            // H.262 6.2.2.4: component/NTSC source labels, SMPTE 170M
            // colour description, and a 16x16 display rectangle.
            let at = bytes.windows(4).position(|b| b == [0, 0, 1, 0xb8]).unwrap();
            bytes.splice(
                at..at,
                [
                    0,
                    0,
                    1,
                    0xb5,
                    if index == 0 { 0x21 } else { 0x25 },
                    6,
                    6,
                    6,
                    0,
                    0x42,
                    0,
                    0x80,
                ],
            );
            let length = u16::from_be_bytes([bytes[2052], bytes[2053]]) + 12;
            bytes[2052..2054].copy_from_slice(&length.to_be_bytes());
            if change_aspect && index == 1 {
                let at = bytes.windows(4).position(|b| b == [0, 0, 1, 0xb3]).unwrap();
                bytes[at + 7] = (bytes[at + 7] & 15) | 0x30;
            }
            let sector = 100 + index as u32 * 2;
            for at in [0x2d, 0x40b] {
                bytes[at..at + 4].copy_from_slice(&sector.to_be_bytes());
            }
            bytes[0x40f..0x413].copy_from_slice(&1_u32.to_be_bytes());
            bytes[0x413..0x41f].fill(0); // No single-reference still.
            bytes[0x41f..0x421].copy_from_slice(&(index as u16 + 1).to_be_bytes());
            bytes[0x422] = 1;
            let padding = 4096 - bytes.len() - 6;
            bytes.extend([0, 0, 1, 0xbe, (padding >> 8) as u8, padding as u8]);
            bytes.resize(4096, 0);
            let cell = Cell {
                category: if index == 0 { 0 } else { 0x0200 },
                still_seconds: 0,
                command: 0,
                first_sector: dvd_p4_dvd_ifo::VobSector(sector),
                last_vobu_start: dvd_p4_dvd_ifo::VobSector(sector),
                last_sector: dvd_p4_dvd_ifo::VobSector(sector + 1),
                vob_id: index as u16 + 1,
                cell_id: 1,
            };
            let mut buffer = PsramBuffer::try_allocate(bytes.len()).unwrap();
            buffer.as_mut().copy_from_slice(&bytes);
            sectors
                .send(SectorBatch {
                    source_offset: index as u64 * 4096,
                    navigation: Some(NavigationRead {
                        sector,
                        cell,
                        clock_reset: index != 0,
                    }),
                    subtitles: SubtitleRoute::default(),
                    audio: None,
                    buffer,
                    len: bytes.len(),
                    gap: false,
                })
                .unwrap();
        }
        drop(sectors);
        let result = decode_run(
            &input,
            &commands,
            &recycle,
            &audio_returned,
            true,
            None.into(),
        );
        if change_aspect {
            assert!(
                result
                    .err()
                    .expect("changed output aspect must be rejected")
                    .to_string()
                    .contains("clock-reset cell changed video format")
            );
            continue;
        }
        let report = result.unwrap();
        drop(commands);
        let mut formats = 0;
        let mut audio_segments = 0;
        let mut frames = Vec::new();
        for command in output {
            match command {
                LinkCommand::NewFormat(_, _) => formats += 1,
                LinkCommand::Ac3ClockSegment => {
                    assert!(link_order_barrier(&command));
                    audio_segments += 1;
                }
                LinkCommand::Frame(frame) => frames.push(frame.pts_90khz),
                _ => (),
            }
        }
        assert_eq!(formats, 1, "an input clock reset must not flush the output");
        assert_eq!(audio_segments, 1);
        assert_eq!(
            frames,
            (0..6)
                .map(|n| u64::from(origin) + n * 3600)
                .collect::<Vec<_>>()
        );
        assert_eq!(report.decoded_frames, 6);
        let state = report.subtitles.unwrap();
        assert_eq!(state.clock_segments.len(), 1);
        assert_eq!(
            state.clock_segments[0].output_start,
            u64::from(origin) + 10800
        );
        assert_eq!(
            shift_pts(6943, state.output_pts_offset),
            u64::from(origin) + 10800 - 663
        );
    }
}

#[test]
fn menu_still_reaches_p4_output_while_the_input_route_is_open() {
    let original = gray_program_stream();
    let video_end = 6 + usize::from(u16::from_be_bytes([original[4], original[5]]));
    let mut video = original[..video_end - 4].to_vec();
    let length = u16::try_from(video.len() - 6).unwrap().to_be_bytes();
    video[4..6].copy_from_slice(&length);
    let mut bytes = vec![0; 5 * 2048];
    bytes[..2048]
        .copy_from_slice(&include_bytes!("../../../testdata/generated/nav/stills.bin")[..2048]);
    // H.222.0 length-delimited padding fills each sector outside NAV/PES.
    bytes[..6].copy_from_slice(&[0, 0, 1, 0xbe, 0, 32]);
    for sector in 1..4 {
        bytes[sector * 2048..sector * 2048 + 6].copy_from_slice(&[0, 0, 1, 0xbe, 7, 0xfa]);
    }
    bytes[4 * 2048..4 * 2048 + video.len()].copy_from_slice(&video);
    let padding_at = 4 * 2048 + video.len();
    let padding_len = u16::try_from(bytes.len() - padding_at - 6)
        .unwrap()
        .to_be_bytes();
    bytes[padding_at..padding_at + 6].copy_from_slice(&[
        0,
        0,
        1,
        0xbe,
        padding_len[0],
        padding_len[1],
    ]);
    let cell = Cell {
        category: 0,
        still_seconds: 0,
        command: 0,
        first_sector: dvd_p4_dvd_ifo::VobSector(100),
        last_vobu_start: dvd_p4_dvd_ifo::VobSector(100),
        last_sector: dvd_p4_dvd_ifo::VobSector(110),
        vob_id: 1,
        cell_id: 1,
    };
    let subtitles = SubtitleRoute {
        navigation: Some(NavigationOverlay {
            preferred_button: 1,
            subtitles_enabled: false,
            prohibited: 0,
            root_menu_bit: 10,
        }),
        ..SubtitleRoute::default()
    };
    let (sectors, batches) = mpsc::sync_channel(1);
    let (commands, output) = mpsc::sync_channel(64);
    let (recycle, _returned) = mpsc::channel();
    let (_audio_recycle, audio_returned) = mpsc::channel();
    let mut buffer = PsramBuffer::try_allocate(bytes.len()).unwrap();
    buffer.as_mut().copy_from_slice(&bytes);
    sectors
        .send(SectorBatch {
            source_offset: 0,
            navigation: Some(NavigationRead {
                sector: 100,
                cell,
                clock_reset: false,
            }),
            subtitles,
            audio: None,
            buffer,
            len: bytes.len(),
            gap: false,
        })
        .unwrap();
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            decode_run(
                &batches,
                &commands,
                &recycle,
                &audio_returned,
                false,
                None.into(),
            )
            .map_err(|error| error.to_string())
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let received = loop {
            match output.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(command) => match command {
                    LinkCommand::Frame(frame) => {
                        break Some(frame.pts_90khz);
                    }
                    LinkCommand::AudioEnd => break None,
                    _ => {}
                },
                Err(_) => break None,
            }
        };
        drop(sectors);
        assert_eq!(worker.join().unwrap().unwrap().decoded_frames, 1);
        assert_eq!(received, Some(0), "still picture must precede route EOF");
    });
}

#[test]
fn silent_p4_decode_finishes_without_pcm_and_ignores_unselected_audio() {
    let with_audio = gray_program_stream();
    let audio_start = with_audio
        .windows(4)
        .position(|bytes| bytes == [0, 0, 1, 0xbd])
        .unwrap();
    let selected = AudioStream {
        codec: AudioCodec::Lpcm,
        stream_number: 0,
        channels: 2,
        lpcm: None,
    };
    for (ps, audio, must_fail) in [
        (&with_audio[..audio_start], None, false),
        (with_audio.as_slice(), None, false),
        (&with_audio[..audio_start], Some(selected), true),
    ] {
        for split in [1, 7, ps.len()] {
            let (sectors, input) = mpsc::sync_channel(ps.len());
            let (commands, output) = mpsc::sync_channel(ps.len() + 16);
            let (recycle, returned) = mpsc::channel();
            let (_audio_recycle, audio_returned) = mpsc::channel();
            for chunk in ps.chunks(split) {
                let mut buffer = PsramBuffer::try_allocate(chunk.len()).unwrap();
                buffer.as_mut().copy_from_slice(chunk);
                sectors
                    .send(SectorBatch {
                        source_offset: 0,
                        navigation: None,
                        subtitles: SubtitleRoute::default(),
                        audio,
                        buffer,
                        len: chunk.len(),
                        gap: false,
                    })
                    .unwrap();
            }
            drop(sectors);
            let result = decode_run(
                &input,
                &commands,
                &recycle,
                &audio_returned,
                true,
                None.into(),
            );
            if must_fail {
                assert!(
                    matches!(result, Err(SessionFailure::Media(message)) if message.contains("no DVD LPCM"))
                );
                continue;
            }
            result.unwrap();
            drop(commands);
            let mut pictures = 0;
            for event in output {
                match event {
                    LinkCommand::Frame(frame) => {
                        pictures += 1;
                        assert_eq!(frame.pts_90khz, 0);
                        assert_eq!(frame.data_len, 384);
                        assert!(frame.pooled.as_ref().iter().all(|&sample| sample == 128));
                    }
                    LinkCommand::Audio(_) => panic!("silent route produced PCM"),
                    LinkCommand::NewFormat(_, _)
                    | LinkCommand::MenuOverlay { .. }
                    | LinkCommand::MenuState { .. }
                    | LinkCommand::InputConsumed
                    | LinkCommand::AudioEnd
                    | LinkCommand::CancelRoute
                    | LinkCommand::Ac3Packet { .. }
                    | LinkCommand::Ac3Reset
                    | LinkCommand::Ac3ClockSegment
                    | LinkCommand::DtsPacket { .. }
                    | LinkCommand::DtsReset => {}
                }
            }
            assert_eq!(pictures, 1);
            assert_eq!(returned.try_iter().count(), ps.len().div_ceil(split));
        }
    }
}

#[test]
fn p4_decode_pipeline_runs_without_companion_or_board() {
    let ps = gray_program_stream();
    for split in [1, 7, ps.len()] {
        let (sectors, input) = mpsc::sync_channel(ps.len());
        let (commands, output) = mpsc::sync_channel(ps.len() + 16);
        let (recycle, returned) = mpsc::channel();
        let (_audio_recycle, audio_returned) = mpsc::channel();
        for chunk in ps.chunks(split) {
            let mut buffer = PsramBuffer::try_allocate(chunk.len()).unwrap();
            buffer.as_mut().copy_from_slice(chunk);
            sectors
                .send(SectorBatch {
                    source_offset: 0,
                    navigation: None,
                    subtitles: SubtitleRoute::default(),
                    audio: Some(AudioStream {
                        codec: AudioCodec::Lpcm,
                        stream_number: 0,
                        channels: 2,
                        lpcm: None,
                    }),
                    buffer,
                    len: chunk.len(),
                    gap: false,
                })
                .unwrap();
        }
        drop(sectors);
        let report = decode_run(
            &input,
            &commands,
            &recycle,
            &audio_returned,
            true,
            None.into(),
        )
        .unwrap();
        assert_eq!(report.private_packets, 1);
        drop(commands);
        let (priority_sender, priority_receiver) = mpsc::sync_channel(16);
        for event in output
            .into_iter()
            .filter(|event| !matches!(event, LinkCommand::InputConsumed))
        {
            priority_sender.send(event).unwrap();
        }
        drop(priority_sender);
        let mut deferred = VecDeque::new();
        let ordered: Vec<_> = std::iter::from_fn(|| {
            next_link_command(&priority_receiver, None, &mut deferred, || (None, 1))
        })
        .collect();
        assert!(matches!(ordered[0], LinkCommand::NewFormat(_, _)));
        assert!(matches!(ordered[1], LinkCommand::Audio(_)));
        assert!(matches!(ordered[2], LinkCommand::AudioEnd));
        assert!(matches!(ordered[3], LinkCommand::Frame(_)));
        let events: Vec<_> = ordered
            .into_iter()
            .filter(|event| !matches!(event, LinkCommand::AudioEnd))
            .collect();
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0], LinkCommand::NewFormat(_, _)));
        let frame_event = events
            .iter()
            .find(|e| matches!(e, LinkCommand::Frame(_)))
            .unwrap();
        let LinkCommand::Frame(frame) = frame_event else {
            panic!("expected video")
        };
        assert_eq!(
            (frame.layout.visible_width, frame.layout.visible_height),
            (16, 16)
        );
        assert_eq!(frame.pts_90khz, 0);
        assert_eq!(frame.data_len, 384);
        if split == ps.len() {
            check_reserve_scheduling(frame);
        }
        assert!(frame.pooled.as_ref().iter().all(|&sample| sample == 128));
        let audio_event = events
            .iter()
            .find(|e| matches!(e, LinkCommand::Audio(_)))
            .unwrap();
        let LinkCommand::Audio(audio) = audio_event else {
            panic!("expected PCM")
        };
        assert_eq!(audio.len, 320);
        assert_eq!(audio.first_sample, 0);
        assert!(
            audio.buffer.as_ref()[audio.offset..audio.offset + audio.len]
                .iter()
                .all(|&b| b == 0)
        );
        assert_eq!(returned.try_iter().count(), ps.len().div_ceil(split));

        // A small PCM reserve must not discard an otherwise valid picture.
        // Start after one prior picture so the old stride policy would skip it.
        let observed = Arc::new(std::sync::Mutex::new(SessionOutput {
            audio_buffered_frames: Some(3_000),
            ..SessionOutput::default()
        }));
        let backend = IsoBackend {
            unit_attention: false,
            iso: Vec::new(),
            output: Arc::clone(&observed),
            pending: None,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let mut control =
            PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        let mut transport = PlaybackSession::new(backend, control);
        let mut av = AvState::default();
        let mut link_report = LinkReport {
            frames: 1,
            ..LinkReport::default()
        };
        let (audio_return, _returned_audio) = mpsc::channel();
        for event in events {
            handle_command(
                &mut transport,
                event,
                &mut av,
                &mut link_report,
                &audio_return,
            )
            .unwrap();
        }
        assert_eq!(observed.lock().unwrap().frames, 1);
        assert_eq!((link_report.frames, link_report.dropped_frames), (2, 0));
    }
}

#[test]
fn decode_pipeline_exits_when_output_is_cancelled() {
    let ps = gray_program_stream();
    let (sectors, input) = mpsc::sync_channel(1);
    let (commands, output) = mpsc::sync_channel(1);
    let (recycle, _returned) = mpsc::channel();
    let (_audio_recycle, audio_returned) = mpsc::channel();
    let mut buffer = PsramBuffer::try_allocate(ps.len()).unwrap();
    buffer.as_mut().copy_from_slice(&ps);
    sectors
        .send(SectorBatch {
            source_offset: 0,
            navigation: None,
            subtitles: SubtitleRoute::default(),
            audio: Some(AudioStream {
                codec: AudioCodec::Lpcm,
                stream_number: 0,
                channels: 2,
                lpcm: None,
            }),
            buffer,
            len: ps.len(),
            gap: false,
        })
        .unwrap();
    drop(sectors);
    drop(output);
    assert!(
        decode_run(
            &input,
            &commands,
            &recycle,
            &audio_returned,
            true,
            None.into()
        )
        .is_err()
    );
}

#[test]
fn p4_engine_routes_selected_ac3_and_ignores_lpcm() {
    // 768-byte AC-3 frame from the project's encoded silence fixture.
    // Source and binary-oracle records: testdata/ac3/manifest.json.
    let mut ps = gray_program_stream();
    ps.extend([0, 0, 1, 0xbd, 3, 12, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1]);
    ps.extend([0x82, 1, 0, 1]);
    ps.extend_from_slice(&include_bytes!("../../../testdata/ac3/silence.ac3")[..768]);
    for (split, target) in [(1, None), (317, Some(3001)), (ps.len(), None)] {
        let (sectors, input) = mpsc::sync_channel(ps.len());
        let (commands, output) = mpsc::sync_channel(ps.len() + 16);
        let (recycle, _returned) = mpsc::channel();
        let (_audio_recycle, audio_returned) = mpsc::channel();
        for bytes in ps.chunks(split) {
            let mut buffer = PsramBuffer::try_allocate(bytes.len()).unwrap();
            buffer.as_mut().copy_from_slice(bytes);
            sectors
                .send(SectorBatch {
                    source_offset: 0,
                    navigation: None,
                    subtitles: SubtitleRoute::default(),
                    audio: Some(AudioStream {
                        codec: AudioCodec::Ac3,
                        stream_number: 2,
                        channels: 2,
                        lpcm: None,
                    }),
                    buffer,
                    len: bytes.len(),
                    gap: false,
                })
                .unwrap();
        }
        drop(sectors);
        decode_run(
            &input,
            &commands,
            &recycle,
            &audio_returned,
            true,
            target.into(),
        )
        .unwrap();
        drop(commands);
        let mut ac3_packets = 0;
        for event in output {
            if let LinkCommand::Ac3Packet {
                payload,
                pts_90khz,
                channels,
            } = event
            {
                ac3_packets += 1;
                assert_eq!(channels, 2);
                assert_eq!(pts_90khz, Some(0));
                assert_eq!(&payload[..4], &[0x82, 1, 0, 1]);
                assert_eq!(
                    &payload[4..],
                    &include_bytes!("../../../testdata/ac3/silence.ac3")[..768]
                );
            }
        }
        assert_eq!(ac3_packets, 1);
    }
}

#[test]
fn p4_program_stream_routes_mp2_pes_to_audio_command() {
    let input = include_bytes!("../../../testdata/mp2/mono48.mp2");
    let frame_len = dvd_p4_mp2::FrameHeader::parse(input).unwrap().frame_len;
    let mut ps = gray_program_stream();
    // The unselected PES must not change the MP2 clock or produce PCM.
    for (stream, payload) in [
        (0xc2, &input[..frame_len]),
        (0xc3, &input[..7]),
        (0xc3, &input[7..frame_len]),
    ] {
        let length = u16::try_from(payload.len() + 8).unwrap().to_be_bytes();
        ps.extend([
            0, 0, 1, stream, length[0], length[1], 0x80, 0x80, 5, 0x21, 0, 5, 0xbf, 0x21,
        ]);
        ps.extend_from_slice(payload);
    }
    let (sectors, batches) = mpsc::sync_channel(ps.len());
    let (commands, output) = mpsc::sync_channel(ps.len() + 16);
    let (recycle, _returned) = mpsc::channel();
    let (_audio_recycle, audio_returned) = mpsc::channel();
    for bytes in ps.chunks(17) {
        let mut buffer = PsramBuffer::try_allocate(bytes.len()).unwrap();
        buffer.as_mut().copy_from_slice(bytes);
        sectors
            .send(SectorBatch {
                source_offset: 0,
                navigation: None,
                subtitles: SubtitleRoute::default(),
                audio: Some(AudioStream {
                    codec: AudioCodec::Mp2,
                    stream_number: 3,
                    channels: 1,
                    lpcm: None,
                }),
                buffer,
                len: bytes.len(),
                gap: false,
            })
            .unwrap();
    }
    drop(sectors);
    decode_run(
        &batches,
        &commands,
        &recycle,
        &audio_returned,
        true,
        None.into(),
    )
    .unwrap();
    drop(commands);
    let audio: Vec<_> = output
        .into_iter()
        .filter_map(|command| match command {
            LinkCommand::Audio(audio) => Some(audio),
            _ => None,
        })
        .collect();
    assert_eq!(audio.len(), 1);
    assert_eq!(audio[0].first_sample, 0);
    assert_eq!(audio[0].first_timestamp_720khz, 720_000);
    assert_eq!(audio[0].len, MP2_SAMPLES_PER_FRAME * BYTES_PER_SAMPLE_FRAME);
    for frame in audio[0].buffer.as_ref()[..audio[0].len].as_chunks::<4>().0 {
        assert_eq!(&frame[..2], &frame[2..]);
    }
}

#[test]
fn captions_follow_decoded_pictures_and_erase_without_stale_state() {
    let original = gray_program_stream();
    let end = 6 + usize::from(u16::from_be_bytes([original[4], original[5]]));
    let video = &original[14..end];
    let picture = video.windows(4).position(|v| v == [0, 0, 1, 0]).unwrap();
    let mut elementary = video[..picture].to_vec();
    elementary[7] = 0x24; // 16x16, aspect code 2, 30000/1001 fps.
    for pair in [[0x94, 0x29], [0xc8, 0x49], [0x94, 0x2c]] {
        elementary.extend([0, 0, 1, 0xb8, 0, 8, 0, 0x40]);
        // One extra field-1 entry, independently encoded DVD caption wrapper.
        elementary.extend([
            0, 0, 1, 0xb2, 0x43, 0x43, 1, 0xf8, 0x81, 0xff, pair[0], pair[1],
        ]);
        elementary.extend_from_slice(&video[picture..video.len() - 4]);
    }
    elementary.extend([0, 0, 1, 0xb7]);
    let length = u16::try_from(elementary.len() + 8).unwrap().to_be_bytes();
    let mut ps = vec![
        0, 0, 1, 0xe0, length[0], length[1], 0x80, 0x80, 5, 0x21, 0, 1, 0, 1,
    ];
    ps.extend(elementary);
    ps.extend_from_slice(&original[end..]);
    for (split, target) in [1, 17, ps.len()]
        .into_iter()
        .flat_map(|split| [None, Some(3003 * 8)].map(|target| (split, target)))
    {
        let (sectors, input) = mpsc::sync_channel(ps.len());
        let (commands, output) = mpsc::sync_channel(ps.len() + 16);
        let (recycle, _) = mpsc::channel();
        let (_audio_recycle, audio_returned) = mpsc::channel();
        for chunk in ps.chunks(split) {
            let mut buffer = PsramBuffer::try_allocate(chunk.len()).unwrap();
            buffer.as_mut().copy_from_slice(chunk);
            sectors
                .send(SectorBatch {
                    source_offset: 0,
                    navigation: None,
                    subtitles: SubtitleRoute::default(),
                    audio: Some(AudioStream {
                        codec: AudioCodec::Lpcm,
                        stream_number: 0,
                        channels: 2,
                        lpcm: None,
                    }),
                    buffer,
                    len: chunk.len(),
                    gap: false,
                })
                .unwrap();
        }
        drop(sectors);
        decode_run(
            &input,
            &commands,
            &recycle,
            &audio_returned,
            true,
            target.into(),
        )
        .unwrap();
        drop(commands);
        let frames: Vec<_> = output
            .into_iter()
            .filter_map(|event| {
                if let LinkCommand::Frame(frame) = event {
                    Some(frame)
                } else {
                    None
                }
            })
            .collect();
        let text_frame = if target.is_some() { 0 } else { 1 };
        assert_eq!(frames.len(), text_frame + 2);
        if target.is_none() {
            assert!(frames[0].captions.is_none());
        }
        let screens = frames[text_frame].captions.as_ref().expect("paint-on text");
        assert_eq!(screens[0][14 * 32].glyph, 'H');
        assert_eq!(screens[0][14 * 32 + 1].glyph, 'I');
        assert!(frames[text_frame + 1].captions.is_none());
        assert_eq!(frames[text_frame].duration_90khz, 3003);
    }
}

#[test]
fn menu_highlight_is_forced_output_without_forced_spu() {
    use dvd_p4_dvd_menu::nav::{Button, Highlights, Nav, Rect};
    // Independent 2x2 SPU with ordinary display, not forced display.
    let unit = [
        0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 1, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0, 0, 1,
        6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
    ];
    let mut state = SubtitleState::default();
    state
        .configure(SubtitleRoute {
            navigation: Some(NavigationOverlay {
                preferred_button: 1,
                subtitles_enabled: false,
                prohibited: 0,
                root_menu_bit: 10,
            }),
            stream: Some(0),
            palette: [0x00eb_8080; 16],
        })
        .unwrap();
    let mut payload = vec![0x20];
    payload.extend(unit);
    state.push(Some(0), &payload).unwrap();
    let mut buttons = [Button::default(); 36];
    buttons[0] = Button {
        bounds: Rect {
            left: 0,
            right: 1,
            top: 0,
            bottom: 1,
        },
        colour: 1,
        ..Button::default()
    };
    let nav = Nav {
        single_reference_end: None,
        interleave: None,
        sector: 0,
        end_sector: 1,
        vob: 1,
        cell: 1,
        start: 0,
        end: 1,
        highlights: Highlights {
            status: 1,
            start: 0,
            end: 1,
            selection_end: u32::MAX,
            count: 1,
            number_offset: 5,
            numeric_count: 1,
            forced_select: 0,
            forced_action: 0,
            buttons,
            colours: [[0x3210_ffff; 2]; 3],
            prohibited: 0,
        },
    };
    state
        .pipeline
        .as_mut()
        .unwrap()
        .push_nav(nav.clone())
        .unwrap();
    let root_menu_allowed = Arc::new(AtomicBool::new(true));
    state.root_menu_allowed = Some(Arc::clone(&root_menu_allowed));
    let (pixels, forced) = state.picture(0, (2, 2)).unwrap();
    assert!(root_menu_allowed.load(Ordering::Acquire));
    assert!(!state.pipeline.as_ref().unwrap().forced(0).unwrap());
    assert!(forced);
    assert!(
        pixels
            .unwrap()
            .as_ref()
            .as_ref()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[3] == 255)
    );
    let input = dvd_p4_companion_protocol::NavInput {
        epoch: 1,
        action: dvd_p4_companion_protocol::NavAction::Numeric(6),
    };
    state.live_inputs = Some(Arc::new(Mutex::new(VecDeque::from([input]))));
    let update = state.poll_live_menu(0, (2, 2)).unwrap().unwrap();
    assert_eq!(update.selected, 1);
    assert_eq!(update.action, Some([0; 8]));
    assert!(
        state
            .live_inputs
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .is_empty()
    );
    state.action_pending = false;
    let (pixels, forced) = state.picture(1, (2, 2)).unwrap();
    assert!(!forced);
    assert!(pixels.is_none()); // Hidden overlays need no transparent canvas.
    // Deliver an authored forced action to the navigation controller.
    let mut forced_nav = nav;
    forced_nav.start = 2;
    forced_nav.highlights.start = 2;
    forced_nav.highlights.end = 3;
    forced_nav.highlights.forced_action = 1;
    forced_nav.highlights.prohibited = 1 << 10;
    forced_nav.highlights.buttons[0].command = [0x30, 2, 0, 0, 0, 1, 0, 0];
    state
        .pipeline
        .as_mut()
        .unwrap()
        .push_nav(forced_nav)
        .unwrap();
    state.advance(2).unwrap();
    assert!(!root_menu_allowed.load(Ordering::Acquire));
    assert_eq!(state.forced_action, Some([0x30, 2, 0, 0, 0, 1, 0, 0]));
}

#[test]
fn still_menu_retains_navigation_after_its_only_picture() {
    use dvd_p4_dvd_menu::nav::{Button, Highlights, Nav, Rect};
    use dvd_p4_playback::overlay::{MenuInput, MenuInputContext};
    // Independent metadata-only menu: one picture followed by 39 NAV updates.
    // DVDInfo PCI/HLI status 2 preserves the original buttons and commands.
    let mut state = SubtitleState::default();
    state.configure(SubtitleRoute::default()).unwrap();
    let mut buttons = [Button::default(); 36];
    buttons[0].bounds = Rect {
        left: 0,
        right: 1,
        top: 0,
        bottom: 1,
    };
    let mut nav = Nav {
        single_reference_end: Some(1),
        interleave: None,
        sector: 0,
        end_sector: 1,
        vob: 1,
        cell: 1,
        start: 0,
        end: 90_000,
        highlights: Highlights {
            status: 1,
            start: 0,
            end: u32::MAX,
            selection_end: u32::MAX,
            count: 7,
            number_offset: 0,
            numeric_count: 4,
            forced_select: 0,
            forced_action: 0,
            buttons,
            colours: [[0; 2]; 3],
            prohibited: 0,
        },
    };
    state
        .pipeline
        .as_mut()
        .unwrap()
        .push_nav(nav.clone())
        .unwrap();
    state.picture(0, (2, 2)).unwrap();
    nav.single_reference_end = None;
    nav.highlights.status = 2;
    for index in 1..40 {
        nav.sector = index;
        nav.end_sector = index;
        nav.start = index * 90_000;
        nav.end = nav.start + 90_000;
        state
            .pipeline
            .as_mut()
            .unwrap()
            .push_nav(nav.clone())
            .unwrap();
    }
    state.advance(40 * 90_000).unwrap();
    let selection = state
        .pipeline
        .as_mut()
        .unwrap()
        .menu_input(
            MenuInputContext {
                pts_90khz: 40 * 90_000,
                pgc_prohibited: 0,
                paused: false,
                action_pending: false,
            },
            MenuInput::Activate,
        )
        .unwrap();
    assert_eq!(selection.button, 1);
    assert_eq!(selection.action, Some([0; 8]));
}

#[test]
fn selected_spu_renders_to_frame_associated_psram_overlay() {
    // Independent opaque forced-display two-field SPU, 2x2 at native origin.
    let unit = [
        0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 0, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0, 0, 1,
        6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
    ];
    let mut ps = vec![0, 0, 1, 0xbd, 0, 45, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1, 0x22];
    ps.extend(unit);
    ps.extend(gray_program_stream());
    for split in [1, 13, ps.len()] {
        let (sectors, input) = mpsc::sync_channel(ps.len());
        let (commands, output) = mpsc::sync_channel(ps.len() + 16);
        let (recycle, _) = mpsc::channel();
        let (_audio_recycle, audio_returned) = mpsc::channel();
        for chunk in ps.chunks(split) {
            let mut buffer = PsramBuffer::try_allocate(chunk.len()).unwrap();
            buffer.as_mut().copy_from_slice(chunk);
            sectors
                .send(SectorBatch {
                    source_offset: 0,
                    navigation: None,
                    subtitles: SubtitleRoute {
                        navigation: None,
                        stream: Some(2),
                        palette: [0x00eb_8080; 16],
                    },
                    audio: Some(AudioStream {
                        codec: AudioCodec::Lpcm,
                        stream_number: 0,
                        channels: 2,
                        lpcm: None,
                    }),
                    buffer,
                    len: chunk.len(),
                    gap: false,
                })
                .unwrap();
        }
        drop(sectors);
        decode_run(
            &input,
            &commands,
            &recycle,
            &audio_returned,
            true,
            None.into(),
        )
        .unwrap();
        drop(commands);
        let frame = output
            .into_iter()
            .find_map(|event| {
                if let LinkCommand::Frame(frame) = event {
                    Some(frame)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(
            frame.picture_flags & (VideoFrame::HAS_DVD_OVERLAY | VideoFrame::FORCED_DVD_OVERLAY),
            VideoFrame::HAS_DVD_OVERLAY | VideoFrame::FORCED_DVD_OVERLAY
        );
        let overlay = frame.overlay.unwrap();
        let pixels = overlay.as_ref().as_ref();
        assert_eq!(pixels.len(), 2 * 2 * 4);
        assert_eq!(&pixels[..4], &[254, 254, 254, 255]);
        assert_eq!(&pixels[2 * 4..2 * 4 + 4], &[254, 254, 254, 255]);
        assert_eq!((overlay.rectangle.width, overlay.rectangle.height), (2, 2));
    }
}

#[test]
fn unchanged_subtitles_share_storage_and_expiration_clears_the_overlay() {
    let mut state = SubtitleState::default();
    state
        .configure(SubtitleRoute {
            navigation: None,
            stream: Some(0),
            palette: [0x00eb_8080; 16],
        })
        .unwrap();
    let packet = [
        0x20, 0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 1, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0,
        0, 1, 6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
    ];
    state.push(Some(0), &packet).unwrap();
    let (first, forced) = state.picture(0, (16, 16)).unwrap();
    assert!(!forced);
    let first = first.unwrap();
    let second = state.picture(500, (16, 16)).unwrap().0.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(state.picture(1024, (16, 16)).unwrap().0.is_none());
    assert_eq!(&first.as_ref().as_ref()[..4], &[254, 254, 254, 255]);
    state.reset().unwrap();
    assert!(state.picture(0, (16, 16)).unwrap().0.is_none());
}

#[test]
fn read_gap_discards_subtitle_state_before_video_recovery() {
    // Independent forced 2x2 SPU with an active interval spanning the gap.
    let mut subtitle = vec![0, 0, 1, 0xbd, 0, 45, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1, 0x20];
    subtitle.extend([
        0, 36, 0, 6, 0x90, 0xa0, 0, 0, 0, 30, 0, 3, 0x32, 0x10, 4, 0xff, 0xff, 5, 0, 0, 1, 0, 0, 1,
        6, 0, 4, 0, 5, 0xff, 0, 1, 0, 30, 2, 0xff,
    ]);
    let (sectors, input) = mpsc::sync_channel(3);
    let (commands, output) = mpsc::sync_channel(16);
    let (recycle, _) = mpsc::channel();
    let (_audio_recycle, audio_returned) = mpsc::channel();
    for (bytes, gap) in [
        (subtitle, false),
        (vec![0], true),
        (gray_program_stream(), false),
    ] {
        let mut buffer = PsramBuffer::try_allocate(bytes.len()).unwrap();
        buffer.as_mut().copy_from_slice(&bytes);
        sectors
            .send(SectorBatch {
                source_offset: 0,
                navigation: None,
                subtitles: SubtitleRoute {
                    navigation: None,
                    stream: Some(0),
                    palette: [0x00eb_8080; 16],
                },
                audio: Some(AudioStream {
                    codec: AudioCodec::Lpcm,
                    stream_number: 0,
                    channels: 2,
                    lpcm: None,
                }),
                buffer,
                len: bytes.len(),
                gap,
            })
            .unwrap();
    }
    drop(sectors);
    decode_run(
        &input,
        &commands,
        &recycle,
        &audio_returned,
        true,
        None.into(),
    )
    .unwrap();
    drop(commands);
    let frames: Vec<_> = output
        .into_iter()
        .filter_map(|event| match event {
            LinkCommand::Frame(frame) => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].overlay.is_none());
    assert_eq!(frames[0].picture_flags & VideoFrame::HAS_DVD_OVERLAY, 0);
}

#[test]
fn pre_roll_trims_lpcm_and_rebases_output_samples() {
    for target in [1, 600, 1199, 1200] {
        let ps = gray_program_stream();
        let (sectors, input) = mpsc::sync_channel(1);
        let (commands, output) = mpsc::sync_channel(16);
        let (recycle, _) = mpsc::channel();
        let (_audio_recycle, audio_returned) = mpsc::channel();
        let mut buffer = PsramBuffer::try_allocate(ps.len()).unwrap();
        buffer.as_mut().copy_from_slice(&ps);
        sectors
            .send(SectorBatch {
                source_offset: 0,
                navigation: None,
                subtitles: SubtitleRoute::default(),
                audio: Some(AudioStream {
                    codec: AudioCodec::Lpcm,
                    stream_number: 0,
                    channels: 2,
                    lpcm: None,
                }),
                buffer,
                len: ps.len(),
                gap: false,
            })
            .unwrap();
        drop(sectors);
        decode_run(
            &input,
            &commands,
            &recycle,
            &audio_returned,
            true,
            Some(target).into(),
        )
        .unwrap();
        drop(commands);
        let mut packets = 0;
        let mut input_consumed = false;
        for event in output {
            match event {
                LinkCommand::Frame(_) => panic!("picture before target escaped pre-roll"),
                LinkCommand::Audio(audio) => {
                    packets += 1;
                    let skip = target.div_ceil(15) as usize;
                    assert_eq!(audio.first_sample, 0);
                    assert_eq!(audio.first_timestamp_720khz, skip as u64 * 15);
                    assert_eq!(audio.len, (80 - skip) * 4);
                }
                LinkCommand::InputConsumed => input_consumed = true,
                LinkCommand::NewFormat(_, _)
                | LinkCommand::MenuOverlay { .. }
                | LinkCommand::MenuState { .. }
                | LinkCommand::AudioEnd
                | LinkCommand::CancelRoute
                | LinkCommand::Ac3Packet { .. }
                | LinkCommand::Ac3Reset
                | LinkCommand::Ac3ClockSegment
                | LinkCommand::DtsPacket { .. }
                | LinkCommand::DtsReset => {}
            }
        }
        assert_eq!(packets, usize::from(target < 1186));
        assert!(
            input_consumed,
            "pre-roll must wake the input reader without A/V output"
        );
    }
}

// Generated ISO integration uses a local drive and output recorder. It runs the
// production session, including its link task, without USB or a physical P4.
#[derive(Default)]
struct SessionOutput {
    nav_inputs: VecDeque<dvd_p4_companion_protocol::NavInput>,
    menu_states: Vec<dvd_p4_companion_protocol::MenuState>,
    audio_buffered_frames: Option<u32>,
    drive_reads: u64,
    video_before_audio_end: Option<u64>,
    pictures: Vec<(u64, [u8; 32], [u8; 32])>,
    pcm: Vec<u8>,
    first_audio_pts: Option<u64>,
    caption_frames: u64,
    audio: Option<AudioConfig>,
    audio_end: Option<AudioEnd>,
    video: Option<VideoConfig>,
    frames: u64,
    samples: u64,
    overlays: u64,
    transparent_overlays: u64,
    overlay_bounds: Vec<(usize, usize, usize, usize)>,
    forced_overlays: u64,
    last_pts: Option<u64>,
    configured: bool,
    finished: bool,
    surround_formats: u8,
}

impl SessionOutput {
    fn video_capacity(&self) -> u32 {
        match self
            .video_before_audio_end
            .filter(|_| self.audio_end.is_none())
        {
            Some(limit) => u32::try_from(limit.saturating_sub(self.frames)).unwrap_or(u32::MAX),
            None => u32::MAX,
        }
    }
}

struct IsoBackend {
    unit_attention: bool,
    iso: Vec<u8>,
    output: Arc<std::sync::Mutex<SessionOutput>>,
    pending: Option<MmcRequest>,
    deadline: Instant,
}

struct IsoPorts<'a> {
    backend: &'a mut IsoBackend,
    control: &'a mut PlaybackControl,
}
impl std::ops::Deref for IsoPorts<'_> {
    type Target = IsoBackend;
    fn deref(&self) -> &Self::Target {
        self.backend
    }
}
impl std::ops::DerefMut for IsoPorts<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.backend
    }
}
impl SessionAdapter for IsoBackend {
    fn audio_buffered_frames(&self) -> Option<u32> {
        self.output.lock().unwrap().audio_buffered_frames
    }
    fn supports_surround(&self, sample_rate: u32, bits: u8) -> bool {
        self.output.lock().unwrap().surround_formats
            & dvd_p4_companion_protocol::Capabilities::surround_format_bit(sample_rate, bits)
            != 0
    }
    fn bind<'a>(
        &'a mut self,
        control: &'a mut PlaybackControl,
    ) -> impl DriveBackend + OutputBackend + ControlBackend + 'a {
        IsoPorts {
            backend: self,
            control,
        }
    }
    fn audio_capacity(&self) -> u32 {
        u32::MAX
    }
    fn video_capacity(&self) -> u32 {
        self.output.lock().unwrap().video_capacity()
    }
    fn audio_packet_frames(&self) -> usize {
        1024
    }
}

impl MmcTransport for IsoPorts<'_> {
    type Error = BackendError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, BackendError> {
        if Instant::now() > self.deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "ISO session deadline").into());
        }
        assert_eq!(data.len(), request.transfer_len as usize);
        let cdb = request.cdb.as_bytes();
        if cdb[0] == 0 && std::mem::take(&mut self.unit_attention) {
            return Ok(MmcCompletion {
                scsi_status: 2,
                host_status: 0,
                driver_status: 0,
                residual: 0,
                duration_ms: 0,
                sense: dvd_p4_mmc::SenseData::new(&[0x70, 0, 6]).unwrap(),
            });
        }
        match cdb[0] {
            0xad if cdb[7] == 1 => {
                data.fill(0);
                data[1] = 6;
            }
            0xa4 if cdb[10] == 8 => {
                data.fill(0);
                data[1] = 6;
                // Synthetic image transport does not enforce drive regions.
            }
            0x00 => assert!(data.is_empty()),
            0x12 => {
                data.fill(0);
                data[0] = 5;
                data[1] = 0x80;
            }
            0x25 => {
                data[..4].copy_from_slice(&((self.iso.len() / 2048 - 1) as u32).to_be_bytes());
                data[4..].copy_from_slice(&2048_u32.to_be_bytes());
            }
            0xa8 => {
                self.output.lock().unwrap().drive_reads += 1;
                let lba = u32::from_be_bytes(cdb[2..6].try_into().unwrap()) as usize;
                let blocks = u32::from_be_bytes(cdb[6..10].try_into().unwrap()) as usize;
                assert_eq!(data.len(), blocks * 2048);
                let source = self
                    .iso
                    .get(lba * 2048..(lba + blocks) * 2048)
                    .ok_or(BackendError::InvalidState("ISO read outside image"))?;
                data.copy_from_slice(source);
            }
            _ => return Err(BackendError::InvalidState("unexpected ISO drive command")),
        }
        Ok(MmcCompletion {
            scsi_status: 0,
            host_status: 0,
            driver_status: 0,
            residual: 0,
            duration_ms: 0,
            sense: dvd_p4_mmc::SenseData::EMPTY,
        })
    }
}

impl DriveBackend for IsoPorts<'_> {
    fn begin_mmc(&mut self, request: MmcRequest, _: &[u8]) -> Result<u32, BackendError> {
        assert!(self.pending.replace(request).is_none());
        Ok(1)
    }
    fn finish_mmc(
        &mut self,
        token: u32,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, BackendError> {
        assert_eq!(token, 1);
        assert_eq!(self.pending.take(), Some(request));
        self.execute(request, data)
    }
}

impl ControlBackend for IsoPorts<'_> {
    fn control(&self) -> &PlaybackControl {
        self.control
    }
    fn control_mut(&mut self) -> &mut PlaybackControl {
        self.control
    }
    fn receive_async(&mut self) -> Result<(), BackendError> {
        if self.output.lock().unwrap().video_before_audio_end.is_some() {
            if Instant::now() > self.deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "video clock awaiting audio end",
                )
                .into());
            }
            thread::sleep(Duration::from_millis(1));
            return Ok(());
        }
        Err(BackendError::InvalidState(
            "unlimited output must not wait for input",
        ))
    }
    fn take_nav_input(&mut self) -> Option<dvd_p4_companion_protocol::NavInput> {
        self.output.lock().unwrap().nav_inputs.pop_front()
    }
    fn menu_state(
        &mut self,
        state: dvd_p4_companion_protocol::MenuState,
    ) -> Result<(), BackendError> {
        self.output.lock().unwrap().menu_states.push(state);
        Ok(())
    }
    fn report_selection(&mut self, _: u32, applied: bool) -> Result<(), BackendError> {
        assert!(applied);
        let mut output = self.output.lock().unwrap();
        assert_eq!(output.audio.is_some(), self.control.has_audio());
        if let Some(audio) = output.audio {
            assert_eq!(audio.epoch, output.video.unwrap().epoch);
        }
        output.configured = true;
        Ok(())
    }
}

impl OutputBackend for IsoPorts<'_> {
    fn audio_buffered_frames(&self) -> Option<u32> {
        self.output.lock().unwrap().audio_buffered_frames
    }
    fn supports_surround(&self, sample_rate: u32, bits: u8) -> bool {
        self.output.lock().unwrap().surround_formats
            & dvd_p4_companion_protocol::Capabilities::surround_format_bit(sample_rate, bits)
            != 0
    }
    fn finish_audio(&mut self, end: AudioEnd) -> Result<(), BackendError> {
        let mut output = self.output.lock().unwrap();
        assert_eq!(output.audio.unwrap().epoch, end.epoch);
        assert_eq!(output.samples, end.end_sample);
        output.audio_end = Some(end);
        Ok(())
    }
    fn configure_silent(&mut self, _epoch: u32) -> Result<(), BackendError> {
        self.output.lock().unwrap().audio = None;
        Ok(())
    }
    fn configure_audio(&mut self, config: AudioConfig) -> Result<(), BackendError> {
        self.output.lock().unwrap().audio = Some(config);
        Ok(())
    }
    fn configure_video(&mut self, config: VideoConfig) -> Result<(), BackendError> {
        self.output.lock().unwrap().video = Some(config);
        Ok(())
    }
    fn send_audio(&mut self, pts: u64, first: u64, samples: &[u8]) -> Result<(), BackendError> {
        let mut output = self.output.lock().unwrap();
        assert!(output.configured);
        let frame_bytes = output.audio.unwrap().bytes_per_frame();
        assert_eq!(samples.len() % frame_bytes, 0);
        assert_eq!(first, output.samples);
        output.first_audio_pts.get_or_insert(pts);
        output.pcm.extend_from_slice(samples);
        output.samples += (samples.len() / frame_bytes) as u64;
        Ok(())
    }
    fn send_video(
        &mut self,
        frame: VideoFrame,
        layout: FrameLayout,
        storage: &[u8],
        captions: Option<&[dvd_p4_cea608::Screen; 4]>,
        overlay: Option<&SubtitlePixels>,
        _overlay_generation: Option<u64>,
    ) -> Result<(), BackendError> {
        let mut output = self.output.lock().unwrap();
        assert!(output.configured);
        let config = output.video.unwrap();
        // Compare native canvases so crop storage does not change picture digests.
        let mut canvas = Vec::new();
        if let Some(overlay) = overlay {
            assert!(overlay.rectangle.fits(config.width, config.height));
            assert_eq!(overlay.as_ref().len(), overlay.rectangle.byte_len());
            canvas.resize(
                usize::from(config.width) * usize::from(config.height) * 4,
                0,
            );
            let rect = overlay.rectangle;
            for (row, pixels) in overlay
                .as_ref()
                .chunks_exact(usize::from(rect.width) * 4)
                .enumerate()
            {
                let start = ((usize::from(rect.y) + row) * usize::from(config.width)
                    + usize::from(rect.x))
                    * 4;
                canvas[start..start + pixels.len()].copy_from_slice(pixels);
            }
        }
        let overlay = canvas.as_slice();
        assert_eq!(frame.epoch, config.epoch);
        assert_eq!(frame.data_len, visible_frame_bytes(layout).unwrap());
        assert!(storage.len() >= frame.data_len as usize);
        assert!(output.last_pts.is_none_or(|last| frame.pts_90khz > last));
        output.last_pts = Some(frame.pts_90khz);
        output.frames += 1;
        use sha2::{Digest, Sha256};
        let mut pixels = Sha256::new();
        for (offset, stride, width, height) in [
            (
                0,
                layout.y_stride,
                layout.visible_width,
                layout.visible_height,
            ),
            (
                layout.cb_offset,
                layout.chroma_stride,
                layout.visible_chroma_width(),
                layout.visible_chroma_height(),
            ),
            (
                layout.cr_offset,
                layout.chroma_stride,
                layout.visible_chroma_width(),
                layout.visible_chroma_height(),
            ),
        ] {
            for row in 0..usize::from(height) {
                let start = offset + row * stride;
                pixels.update(&storage[start..start + usize::from(width)]);
            }
        }
        if let Some(screens) = captions {
            output.caption_frames += 1;
            pixels.update([1]);
            for screen in screens {
                for cell in screen {
                    pixels.update(u32::from(cell.glyph).to_le_bytes());
                    pixels.update([
                        cell.colour,
                        u8::from(cell.underline),
                        u8::from(cell.italics),
                        u8::from(cell.flash),
                    ]);
                }
            }
        } else {
            pixels.update([0]);
        }
        output.pictures.push((
            frame.pts_90khz,
            pixels.finalize().into(),
            Sha256::digest(overlay).into(),
        ));
        if !overlay.is_empty() {
            assert_eq!(
                overlay.len(),
                usize::from(config.width) * usize::from(config.height) * 4
            );
            if overlay.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0) {
                output.overlays += 1;
                if frame.picture_flags & VideoFrame::FORCED_DVD_OVERLAY != 0 {
                    output.forced_overlays += 1;
                }
                let width = usize::from(config.width);
                let bounds = overlay
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(_, pixel)| pixel[3] != 0)
                    .fold(
                        (usize::MAX, usize::MAX, 0, 0),
                        |(left, top, right, bottom), (i, _)| {
                            (
                                left.min(i % width),
                                top.min(i / width),
                                right.max(i % width),
                                bottom.max(i / width),
                            )
                        },
                    );
                output.overlay_bounds.push(bounds);
            } else {
                output.transparent_overlays += 1;
            }
        }
        Ok(())
    }
    fn audio_capacity(&self) -> u32 {
        u32::MAX
    }
    fn video_capacity(&self) -> u32 {
        self.output.lock().unwrap().video_capacity()
    }
    fn audio_packet_frames(&self) -> usize {
        1024
    }
    fn finish(&mut self) -> Result<(), BackendError> {
        assert!(self.pending.is_none());
        self.output.lock().unwrap().finished = true;
        Ok(())
    }
}

#[test]
#[ignore = "requires project-generated DVDP4_TAIL_ISO; exposes long-tail backpressure"]
fn generated_p4_audio_end_releases_long_video_tail() {
    let iso = std::fs::read(std::env::var_os("DVDP4_TAIL_ISO").expect("DVDP4_TAIL_ISO")).unwrap();
    for credit in [None, Some(20)] {
        let output = Arc::new(std::sync::Mutex::new(SessionOutput {
            video_before_audio_end: credit,
            ..SessionOutput::default()
        }));
        let backend = IsoBackend {
            unit_attention: false,
            iso: iso.clone(),
            output: Arc::clone(&output),
            pending: None,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        let (_, result) = run_pipeline(PlaybackSession::new(
            backend,
            PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING),
        ));
        let observed = output.lock().unwrap();
        eprintln!(
            "tail credit={credit:?} frames={} samples={} audio_end={:?} result={result:?}",
            observed.frames, observed.samples, observed.audio_end
        );
        result.unwrap();
        assert_eq!(observed.frames, 180);
        // 0.25 seconds at 48 kHz, padded to eight AC-3 units of 1536 frames.
        assert_eq!(observed.samples, 12_288);
        assert_eq!(observed.audio_end.unwrap().end_sample, 12_288);
    }
}

#[test]
#[ignore = "requires project-generated DVDP4_LINEAR_ISO; no board access"]
fn generated_iso_runs_complete_p4_session() {
    let path = std::env::var_os("DVDP4_LINEAR_ISO").expect("DVDP4_LINEAR_ISO");
    let iso = std::fs::read(&path).unwrap();
    assert_eq!(iso.len() % 2048, 0);
    let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
    let backend = IsoBackend {
        unit_attention: false,
        iso,
        output: Arc::clone(&output),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let report = run_session(PlaybackSession::new(
        backend,
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING),
    ))
    .unwrap();
    eprintln!("generated linear session: {report:?}");
    let output = output.lock().unwrap();
    assert!(output.finished);
    // Six authored seconds at 30000/1001 fps. AC-3 pads the final
    // 1536-sample unit: ceil(6 * 48000 / 1536) * 1536 = 288768.
    assert_eq!(output.frames, 180);
    assert_eq!(output.samples, 288_768);
    assert_eq!(
        output.audio_end,
        Some(AudioEnd {
            epoch: 1,
            end_sample: 288_768
        })
    );
    assert_eq!(output.audio.unwrap().sample_rate, 48_000);
    assert_eq!(output.audio.unwrap().channels, 2);
    assert_eq!(
        (output.video.unwrap().width, output.video.unwrap().height),
        (720, 480)
    );
    assert!(output.overlays > 0);
    assert_eq!(report.frames, output.frames);
    assert_eq!(report.audio_frames, output.samples);
    assert_eq!(report.dropped_frames, 0);
}

#[test]
#[ignore = "requires project-generated DVDP4_AC3_ISO with 5.1 on track 2"]
fn generated_ac3_51_iso_uses_six_channel_p4_output() {
    let control = PlaybackControl::with_audio(
        dvd_p4_player_core::presentation::ChapterSelection::BEGINNING,
        2,
    )
    .unwrap();
    assert_surround_session("DVDP4_AC3_ISO", control);
}

#[test]
#[ignore = "requires project-generated DVDP4_DTS_51_ISO"]
fn generated_dts_51_iso_uses_six_channel_p4_output() {
    assert_surround_session(
        "DVDP4_DTS_51_ISO",
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING),
    );
}

fn assert_surround_session(variable: &str, control: PlaybackControl) {
    let path = std::env::var_os(variable).expect(variable);
    let iso = std::fs::read(path).unwrap();
    let output = Arc::new(std::sync::Mutex::new(SessionOutput {
        surround_formats: dvd_p4_companion_protocol::Capabilities::surround_format_bit(48_000, 16),
        ..SessionOutput::default()
    }));
    let backend = IsoBackend {
        unit_attention: false,
        iso,
        output: Arc::clone(&output),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let report = run_session(PlaybackSession::new(backend, control)).unwrap();
    let output = output.lock().unwrap();
    assert!(output.finished);
    assert_eq!(output.audio.unwrap().channels, 6);
    assert!(output.samples > 0);
    assert_eq!(report.audio_frames, output.samples);
}

#[test]
#[ignore = "requires project-generated DVDP4_LPCM_ISO; no board access"]
fn generated_lpcm_iso_runs_complete_p4_session() {
    let path = std::env::var_os("DVDP4_LPCM_ISO").expect("DVDP4_LPCM_ISO");
    let name = path.to_string_lossy();
    let rate = if name.contains("96k") { 96_000 } else { 48_000 };
    let bits = if name.contains("s20-") {
        20
    } else if name.contains("s24-") {
        24
    } else {
        16
    };
    let expected_frames = u64::from(rate) * 6;
    let iso = std::fs::read(&path).unwrap();
    assert_eq!(iso.len() % 2048, 0);
    let surround = name.contains("5.1");
    let output = Arc::new(std::sync::Mutex::new(SessionOutput {
        surround_formats: if surround {
            dvd_p4_companion_protocol::Capabilities::surround_format_bit(
                rate,
                if bits == 16 { 16 } else { 24 },
            )
        } else {
            0
        },
        ..SessionOutput::default()
    }));
    let backend = IsoBackend {
        unit_attention: false,
        iso,
        output: Arc::clone(&output),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let report = run_session(PlaybackSession::new(
        backend,
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING),
    ))
    .unwrap();
    let output = output.lock().unwrap();
    assert!(output.finished);
    assert_eq!(report.decoded_frames, 180);
    assert_eq!(report.frames + report.dropped_frames, 180);
    assert_eq!(report.audio_frames, expected_frames);
    assert_eq!(output.samples, expected_frames);
    assert_eq!(
        output.audio_end,
        Some(AudioEnd {
            epoch: 1,
            end_sample: expected_frames,
        })
    );
    assert_eq!(output.audio.unwrap().sample_rate, rate);
    assert_eq!(output.audio.unwrap().channels, if surround { 6 } else { 2 });
    assert_eq!(
        output.audio.unwrap().format,
        if bits == 16 {
            SampleFormat::Signed16LittleEndian
        } else {
            SampleFormat::Signed24LittleEndian
        }
    );
    assert_eq!(
        (output.video.unwrap().width, output.video.unwrap().height),
        (352, 240)
    );
    assert_eq!(output.frames, report.frames);
}

#[test]
#[ignore = "requires project-generated DVDP4_MENU_ISO; no board access"]
fn generated_menu_iso_rejects_unsupported_route_before_output() {
    let iso = std::fs::read(std::env::var_os("DVDP4_MENU_ISO").expect("DVDP4_MENU_ISO")).unwrap();
    let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
    let backend = IsoBackend {
        unit_attention: false,
        iso,
        output: Arc::clone(&output),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    // Replace this rejection with menu-route assertions when the shared
    // navigator is connected. Do not silently strip authored commands.
    assert!(
        matches!(run_session(PlaybackSession::new(backend, PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING))), Err(SessionFailure::Selection(message))
        if message == "chapter route: NavigationCommands")
    );
    let output = output.lock().unwrap();
    assert!(!output.configured);
    assert!(!output.finished);
    assert_eq!((output.frames, output.samples), (0, 0));
}

#[test]
#[ignore = "requires project-generated DVDP4_LINEAR_ISO; no board access"]
fn generated_p4_fast_seek_matches_linear_output() {
    check_generated_seek("DVDP4_LINEAR_ISO", false);
}

#[test]
#[ignore = "requires project-generated DVDP4_LINEAR_CC_ISO; no board access"]
fn generated_p4_caption_seek_uses_local_restart() {
    check_generated_seek("DVDP4_LINEAR_CC_ISO", true);
}

fn check_generated_seek(variable: &str, captions_expected: bool) {
    fn run(iso: &[u8], tick: Option<u64>) -> (VideoPlaybackReport, SessionOutput) {
        // Supply a known PCM reserve for the output diagnostic counters.
        let output = Arc::new(std::sync::Mutex::new(SessionOutput {
            audio_buffered_frames: Some(24_000),
            ..SessionOutput::default()
        }));
        let backend = IsoBackend {
            unit_attention: false,
            iso: iso.to_vec(),
            output: Arc::clone(&output),
            pending: None,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        let mut control =
            PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING);
        if let Some(tick) = tick {
            control.install_route(&[true, true]).unwrap();
            control.commit_epoch(1).unwrap();
            control.request_time(1, tick).unwrap();
            control.take_restart().unwrap();
        }
        let report = run_session(PlaybackSession::new(backend, control)).unwrap();
        assert_eq!(report.dropped_frames, 0);
        (
            report,
            Arc::try_unwrap(output).ok().unwrap().into_inner().unwrap(),
        )
    }
    let iso = std::fs::read(std::env::var_os(variable).expect(variable)).unwrap();
    let (_, linear) = run(&iso, None);
    if captions_expected {
        assert!(linear.caption_frames > 0);
    }
    for tick in [2_160_000, 3_240_000] {
        let (report, sought) = run(&iso, Some(tick));
        assert!(report.seek_anchor.is_some(), "wrong seek mode for {tick}");
        let expected: Vec<_> = linear
            .pictures
            .iter()
            .filter(|(pts, _, _)| pts * 8 >= tick)
            .copied()
            .collect();
        assert_eq!(
            sought.pictures, expected,
            "video/subtitle mismatch at {tick}"
        );
        let skip = dvd_p4_playback::preroll::audio_skip(
            linear.first_audio_pts.unwrap() * 8,
            linear.samples as usize,
            Some(tick),
        );
        let expected = &linear.pcm[skip * 4..];
        assert_eq!(sought.pcm.len(), expected.len());
        // Restart changes independent AC-3 dither phase. The generated seek
        // fixture's recorded bound is eight S16 levels; see docs/SEEKING.md.
        let peak = sought
            .pcm
            .as_chunks::<2>()
            .0
            .iter()
            .zip(expected.as_chunks::<2>().0)
            .map(|(actual, expected)| {
                (i32::from(i16::from_le_bytes(*actual)) - i32::from(i16::from_le_bytes(*expected)))
                    .abs()
            })
            .max()
            .unwrap();
        assert!(peak <= 8, "AC-3 difference {peak} at {tick}");
        assert!(sought.finished);
        assert_eq!(sought.audio.unwrap().epoch, 2);
    }
}

#[test]
fn engine_tracks_uncertain_drive_completions_across_both_read_paths() {
    let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
    let backend = IsoBackend {
        iso: vec![],
        output,
        pending: None,
        unit_attention: true,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    let mut session = PlaybackSession::new(
        backend,
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING),
    );
    let ready = MmcRequest::new(commands::test_unit_ready(), DataDirection::None, 0, 1000);
    assert!(!session.execute(ready, &mut []).unwrap().is_good());
    assert_eq!(session.media_generation(), 1);
    assert!(session.execute(ready, &mut []).unwrap().is_good());
    assert_eq!(session.media_generation(), 1);
    let read = MmcRequest::new(
        commands::read_12(1, 1),
        DataDirection::FromDrive,
        2048,
        1000,
    );
    let mut bytes = [0; 2048];
    let token = session.begin_mmc(read, &bytes).unwrap();
    assert!(session.finish_mmc(token, read, &mut bytes).is_err());
    assert_eq!(session.media_generation(), 2);
}

#[test]
#[ignore = "requires project-generated DVDP4_LINEAR_ISO; no board access"]
fn generated_p4_seek_cache_reuses_reads_and_invalidates_on_change() {
    use dvd_p4_player_core::presentation::{ChapterSelection, PlayerCommand, SubtitleSelection};
    let iso =
        std::fs::read(std::env::var_os("DVDP4_LINEAR_ISO").expect("DVDP4_LINEAR_ISO")).unwrap();
    let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
    let backend = IsoBackend {
        iso,
        output: Arc::clone(&output),
        pending: None,
        unit_attention: false,
        deadline: Instant::now() + Duration::from_secs(90),
    };
    let mut control = PlaybackControl::new(dvd_p4_companion_protocol::ChapterSelection::BEGINNING);
    control.install_route(&[true, true]).unwrap();
    control.commit_epoch(1).unwrap();
    let mut session = PlaybackSession::new(backend, control);
    let mut results = Vec::new();
    for attempt in 0..4 {
        let token = attempt + 1;
        if attempt == 2 {
            session.backend.unit_attention = true;
        }
        let command = if attempt == 3 {
            PlayerCommand::Subtitle(SubtitleSelection { track: 2 })
        } else {
            PlayerCommand::Seek(2_160_000)
        };
        session.control_mut().request(token, command).unwrap();
        session.control_mut().take_restart().unwrap();
        *output.lock().unwrap() = SessionOutput::default();
        let (returned, result) = run_pipeline(session);
        session = returned;
        let report = result.unwrap();
        session.finish().unwrap();
        assert!(report.seek_anchor.is_some());
        assert_eq!(session.media_generation(), u64::from(attempt >= 2));
        results.push(std::mem::take(&mut *output.lock().unwrap()));
    }
    assert!(
        results[1].drive_reads < results[0].drive_reads,
        "repeat seek must omit the scan"
    );
    assert_eq!(
        results[2].drive_reads, results[0].drive_reads,
        "unit attention must force a fresh scan"
    );
    assert_eq!(results[0].pictures, results[1].pictures);
    assert_eq!(results[0].pictures, results[2].pictures);
    assert_eq!(results[0].pcm, results[1].pcm);
    assert_eq!(results[0].pcm, results[2].pcm);
    assert_ne!(
        results[0].pictures, results[3].pictures,
        "selected subtitle pixels must change"
    );
    let mut chapter_output = None;
    for (token, command) in [
        (
            5,
            PlayerCommand::Chapter(ChapterSelection {
                title: 1,
                chapter: 2,
            }),
        ),
        (6, PlayerCommand::Seek(0)),
    ] {
        session.control_mut().request(token, command).unwrap();
        session.control_mut().take_restart().unwrap();
        let (returned, result) = run_pipeline(session);
        session = returned;
        result.unwrap();
        session.finish().unwrap();
        let recorded = std::mem::take(&mut *output.lock().unwrap());
        if token == 5 {
            chapter_output = Some(recorded);
        } else {
            let chapter_output = chapter_output.as_ref().unwrap();
            assert!(
                recorded.drive_reads > chapter_output.drive_reads,
                "new chapter must rebuild the index"
            );
            assert_eq!(recorded.pictures, chapter_output.pictures);
            assert!(
                session.control().resume_tick().unwrap() >= 3 * 720_000,
                "seek must clamp to the new chapter, not the old cached route"
            );
        }
    }
}

#[test]
#[ignore = "requires generated DVDP4_SILENT_ISO"]
fn generated_silent_iso_runs_complete_p4_session() {
    let iso =
        std::fs::read(std::env::var_os("DVDP4_SILENT_ISO").expect("DVDP4_SILENT_ISO")).unwrap();
    let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
    let backend = IsoBackend {
        unit_attention: false,
        iso,
        output: Arc::clone(&output),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let report = run_session(PlaybackSession::new(
        backend,
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING),
    ))
    .unwrap();
    let output = output.lock().unwrap();
    assert!(output.finished);
    assert_eq!(output.frames, 180);
    assert_eq!(output.samples, 0);
    assert!(output.audio.is_none());
    assert!(output.audio_end.is_none());
    assert!(output.pcm.is_empty());
    assert!(output.overlays > 0);
    assert_eq!(report.audio_frames, 0);
    assert_eq!(report.frames, 180);
    assert_eq!(report.dropped_frames, 0);
}

#[test]
#[ignore = "requires project-generated DVDP4_MENU_ISO; no board access"]
fn generated_p4_unsupported_action_accepts_the_next_button_without_replay() {
    use dvd_p4_companion_protocol::{NavAction, NavInput};
    let iso = std::fs::read(std::env::var_os("DVDP4_MENU_ISO").expect("DVDP4_MENU_ISO")).unwrap();
    for unsupported in [
        [0x51, 2, 0, 0x81, 0, 0x82, 0, 31], // SetSTN with unsupported link.
        [0, 4, 0, 0, 0, 0, 0, 0],           // Unsupported VM command.
    ] {
        let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
        let backend = IsoBackend {
            unit_attention: false,
            iso: iso.clone(),
            output: Arc::clone(&output),
            pending: None,
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let control =
            PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING);
        let mut session = PlaybackSession::new(backend, control);
        let (mut navigator, generation) = load_navigator(&mut session).unwrap();
        let route = resolve_navigation(&mut session, &mut navigator, generation, |nav| nav.start())
            .unwrap()
            .unwrap();
        let preferred_button = (navigator.machine.system[8] >> 10) as u8;
        let (mut session, report) = run_pipeline_route(
            session,
            Some(ResolvedRoute {
                preferred_button,
                generation,
                root_menu_available: true,
                route: route.clone(),
            }),
        );
        let mut report = report.unwrap();
        let pictures = report.frames;
        assert!(pictures > 0);
        report.forced_action = Some(unsupported);
        let epoch = session.control().result(true).unwrap().epoch;
        output.lock().unwrap().nav_inputs.push_back(NavInput {
            epoch,
            action: NavAction::Select(1),
        });
        let saved_angle = navigator.machine.system[3];
        let next = await_navigation(
            &mut session,
            &mut navigator,
            generation,
            &route,
            &mut report,
        )
        .unwrap()
        .unwrap();
        assert_eq!(next.position.domain, Domain::Title(1));
        assert_eq!(navigator.machine.system[3], saved_angle);
        let output = output.lock().unwrap();
        assert!(
            output
                .menu_states
                .iter()
                .any(|state| state.waiting && state.unsupported)
        );
        assert_eq!(
            output.frames, pictures,
            "rejection must not replay the route"
        );
        assert!(
            !output.finished,
            "rejection must not finish the link session"
        );
    }
}

#[test]
#[ignore = "requires project-generated DVDP4_MENU_ISO; no board access"]
fn generated_p4_title_still_buttons_remain_active_after_decode() {
    use dvd_p4_companion_protocol::{NavAction, NavInput};
    let iso = std::fs::read(std::env::var_os("DVDP4_MENU_ISO").expect("DVDP4_MENU_ISO")).unwrap();
    let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
    let backend = IsoBackend {
        unit_attention: false,
        iso,
        output: Arc::clone(&output),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let control =
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING);
    let mut session = PlaybackSession::new(backend, control);
    let (mut navigator, generation) = load_navigator(&mut session).unwrap();
    let mut route = resolve_navigation(&mut session, &mut navigator, generation, |nav| {
        nav.title(false, 1, 1)?;
        nav.route()
    })
    .unwrap();
    route.cells.last_mut().unwrap().still_seconds = 255;
    let file = {
        let drive = DvdMmcDevice::probe(&mut session).unwrap();
        let mut udf = UdfReader::mount(drive).unwrap();
        udf.find(&["VIDEO_TS", "VTS_01_1.VOB"]).unwrap()
    };
    let start = usize::try_from(file.first_lba.0).unwrap() * 2048;
    let end = start + usize::try_from(file.information_length).unwrap();
    // Project-generated ISO only. Literal DVDInfo PCI/HLI fields define one
    // persistent button with LinkTopCell; no production command encoder.
    for sector in session.backend.iso[start..end].as_chunks_mut::<2048>().0 {
        if sector[0x26..0x2d] != [0, 0, 1, 0xbf, 3, 0xd4, 0] {
            continue;
        }
        let pci = &mut sector[0x2d..0x400];
        pci[0x60..].fill(0);
        pci[0x61] = 1;
        pci[0x66..0x6e].fill(255);
        pci[0x6e..0x70].copy_from_slice(&[0x11, 0]);
        pci[0x71] = 1;
        pci[0x72] = 1;
        pci[0x74] = 1;
        pci[0x94..0x98].fill(1);
        pci[0x98..0xa0].copy_from_slice(&[0x20, 1, 0, 0, 0, 0, 4, 1]);
    }
    let (mut session, report) = run_pipeline_route(
        session,
        Some(ResolvedRoute {
            preferred_button: 1,
            generation,
            root_menu_available: true,
            route: route.clone(),
        }),
    );
    let mut report = report.unwrap();
    assert!(report.frames > 0);
    assert_eq!(report.menu_button_count, 1);
    let epoch = session.control().result(true).unwrap().epoch;
    output.lock().unwrap().nav_inputs.push_back(NavInput {
        epoch,
        action: NavAction::Activate,
    });
    let next = await_navigation(
        &mut session,
        &mut navigator,
        generation,
        &route,
        &mut report,
    )
    .unwrap()
    .unwrap();
    assert_eq!(next.position, route.position);
    let output = output.lock().unwrap();
    assert_eq!(output.frames, report.frames);
    assert!(
        output
            .menu_states
            .iter()
            .any(|state| state.menu && state.waiting && state.count == 1)
    );
}

#[test]
#[ignore = "requires project-generated DVDP4_MENU_ISO; no board access"]
fn generated_p4_navigator_routes_reuse_metadata_and_decode_menu_and_title() {
    use dvd_p4_playback::navigation::{Domain, Navigator};
    let iso = std::fs::read(std::env::var_os("DVDP4_MENU_ISO").expect("DVDP4_MENU_ISO")).unwrap();
    let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
    let backend = IsoBackend {
        unit_attention: false,
        iso,
        output: Arc::clone(&output),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let control =
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING);
    let mut session = PlaybackSession::new(backend, control);
    let drive = DvdMmcDevice::probe(&mut session).unwrap();
    let mut udf = UdfReader::mount(drive).unwrap();
    let mut cache = playback_metadata::Cache::new();
    let manager = cache.load(&mut udf, 0).unwrap();
    let count = VideoManager::parse(manager.as_ref())
        .unwrap()
        .title_set_count();
    let mut sets = Vec::new();
    for set in 1..=count {
        sets.push(cache.load(&mut udf, u8::try_from(set).unwrap()).unwrap());
    }
    let reads = output.lock().unwrap().drive_reads;
    let again = cache.load(&mut udf, 0).unwrap();
    assert_eq!(manager.as_ref(), again.as_ref());
    for set in 1..=count {
        cache.load(&mut udf, u8::try_from(set).unwrap()).unwrap();
    }
    assert_eq!(output.lock().unwrap().drive_reads, reads);
    let mut navigator = Navigator::from_metadata(manager, sets, 2 * 1024 * 1024).unwrap();
    let menu = navigator.start().unwrap().unwrap();
    assert!(matches!(
        menu.position.domain,
        Domain::Manager | Domain::Menu(_)
    ));
    // Literal JumpTT command: docs/DVD_MENUS.md, VM Jump/Call syntax source.
    let title = navigator
        .activate([0x30, 2, 0, 0, 0, 1, 0, 0])
        .unwrap()
        .unwrap();
    assert_eq!(title.position.domain, Domain::Title(1));
    assert_eq!(title.position.title, 1);
    assert!(!title.cells.is_empty());
    assert_eq!(output.lock().unwrap().drive_reads, reads);
    // Read both navigator domains through the P4 file resolver and cell reader.
    // File names are fixture expectations, independent of the resolver mapping.
    for (route, expected) in [(&menu, "VTS_01_0.VOB"), (&title, "VTS_01_1.VOB")] {
        let files = find_route_vobs(&mut udf, route.position.domain, &route.cells).unwrap();
        let expected_file = udf.find(&["VIDEO_TS", expected]).unwrap();
        assert_eq!(files[0].unwrap().first_lba, expected_file.first_lba);
        let mut reader = VobReader::new(
            &files,
            &route.cells,
            route.audio,
            SubtitleRoute {
                navigation: None,
                stream: route.subpicture,
                palette: route.palette,
            },
        )
        .unwrap();
        let mut angles = dvd_p4_playback::angle::Cache::new();
        let mut read_sectors = 0_u64;
        while let Some((_, file, block, count)) = reader
            .next(&mut angles, |sector, bytes| {
                let part = locate_vob(
                    files
                        .iter()
                        .flatten()
                        .map(|file| file.information_length / 2048),
                    u64::from(sector),
                    1,
                )
                .unwrap();
                udf.read_file_blocks(files[part.file].unwrap(), part.block, bytes)
                    .map_err(|error| io::Error::other(format!("{error:?}")))
            })
            .unwrap()
        {
            let mut bytes = vec![0; count as usize * 2048];
            udf.read_file_blocks(file, block, &mut bytes).unwrap();
            // Each sector in this generated fixture starts with a pack header.
            assert!(
                bytes
                    .as_chunks::<2048>()
                    .0
                    .iter()
                    .all(|sector| sector[..4] == [0, 0, 1, 0xba])
            );
            read_sectors += u64::from(count);
        }
        assert_eq!(
            read_sectors,
            route
                .cells
                .iter()
                .map(|cell| u64::from(cell.last_sector.0 - cell.first_sector.0) + 1)
                .sum::<u64>()
        );
        let mut first = vec![0; 2048];
        udf.read_file_blocks(expected_file, route.cells[0].first_sector.0, &mut first)
            .unwrap();
        let mut state = SubtitleState::default();
        state
            .configure(SubtitleRoute {
                navigation: Some(NavigationOverlay {
                    preferred_button: 1,
                    subtitles_enabled: true,
                    prohibited: 0,
                    root_menu_bit: 10,
                }),
                stream: route.subpicture,
                palette: route.palette,
            })
            .unwrap();
        assert!(matches!(
            state.navigation_sector(&first, route.cells[0].first_sector.0 + 1, route.cells[0]),
            Err(SessionFailure::Selection(_))
        ));
        let mut wrong_cell = route.cells[0];
        wrong_cell.vob_id += 1;
        assert!(matches!(
            state.navigation_sector(&first, route.cells[0].first_sector.0, wrong_cell),
            Err(SessionFailure::Selection(_))
        ));
        assert!(find_route_vobs(&mut udf, route.position.domain, &[]).is_err());
        let mut outside = route.cells[0];
        outside.last_sector.0 = u32::MAX;
        assert!(find_route_vobs(&mut udf, route.position.domain, &[outside]).is_err());
        let mut reversed = route.cells[0];
        reversed.first_sector.0 = reversed.last_sector.0 + 1;
        assert!(find_route_vobs(&mut udf, route.position.domain, &[reversed]).is_err());
    }
    cache.clear();
    // The navigator owns its immutable IFO references independently of cache eviction.
    assert_eq!(navigator.route().unwrap().position.domain, Domain::Title(1));
    let generation = session.media_generation();
    let (returned, stale) = run_pipeline_route(
        session,
        Some(ResolvedRoute {
            preferred_button: 1,
            generation: generation.wrapping_add(1),
            root_menu_available: true,
            route: menu.clone(),
        }),
    );
    session = returned;
    assert!(matches!(stale, Err(SessionFailure::Selection(message))
        if message == "navigation route media generation changed"));
    assert!(!output.lock().unwrap().configured);
    let mut video_only = menu.clone();
    video_only.audio = title.audio;
    for (route, preferred_button, frames, samples) in [
        (video_only, 1, 60, 0),
        (menu.clone(), 1, 60, 0),
        (menu, 2, 60, 0),
        (title, 1, 180, 288_768),
    ] {
        *output.lock().unwrap() = SessionOutput::default();
        let (returned, report) = run_pipeline_route(
            session,
            Some(ResolvedRoute {
                preferred_button,
                generation,
                root_menu_available: true,
                route,
            }),
        );
        session = returned;
        let report = report.unwrap();
        assert_eq!(report.decoded_frames, frames);
        assert_eq!(report.frames + report.dropped_frames, frames);
        assert_eq!(report.audio_frames, samples);
        if samples == 0 {
            assert_eq!(report.frames, frames);
            assert_eq!(report.dropped_frames, 0);
        }
        let observed = output.lock().unwrap();
        assert!(observed.configured);
        assert_eq!(
            (observed.frames, observed.samples),
            (report.frames, samples)
        );
        assert!(observed.overlays > 0);
        assert_eq!(observed.transparent_overlays, 0);
        if samples == 0 {
            assert_eq!(observed.forced_overlays, observed.overlays);
            // Fixture authoring rectangles from root-spu.xml. Normal pixels
            // are transparent, so all visible pixels belong to this button.
            let (left, right) = if preferred_button == 1 {
                (30, 340)
            } else {
                (380, 690)
            };
            assert!(
                observed
                    .overlay_bounds
                    .iter()
                    .all(|&(x0, y0, x1, y1)| x0 >= left && x1 <= right && y0 >= 150 && y1 <= 210)
            );
        }
        assert!(!observed.finished, "the caller owns route completion");
    }
}

#[test]
fn css_access_failure_preserves_disc_generation_but_reset_invalidates_it() {
    let backend = IsoBackend {
        unit_attention: false,
        iso: vec![],
        output: Arc::new(std::sync::Mutex::new(SessionOutput::default())),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    let mut session = PlaybackSession::new(
        backend,
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING),
    );
    for qualifier in [0, 1, 2, 3, 4, 5] {
        session.note_drive_completion(&Ok(MmcCompletion {
            scsi_status: 2,
            host_status: 0,
            driver_status: 0,
            residual: 0,
            duration_ms: 0,
            sense: dvd_p4_mmc::SenseData::new(&[0x72, 5, 0x6f, qualifier]).unwrap(),
        }));
        assert_eq!(session.media_generation(), 0);
    }
    session.note_drive_completion(&Ok(MmcCompletion {
        scsi_status: 2,
        host_status: 0,
        driver_status: 0,
        residual: 0,
        duration_ms: 0,
        sense: dvd_p4_mmc::SenseData::new(&[0x72, 6, 0x29, 0]).unwrap(),
    }));
    assert_eq!(session.media_generation(), 1);
}

#[test]
#[ignore = "requires independently encrypted DVDP4_CSS_ISO and its clear DVDP4_TAIL_ISO"]
fn generated_p4_supplied_key_playback_matches_clear_route_across_restarts() {
    let clear = std::fs::read(std::env::var_os("DVDP4_TAIL_ISO").expect("DVDP4_TAIL_ISO")).unwrap();
    let encrypted =
        std::fs::read(std::env::var_os("DVDP4_CSS_ISO").expect("DVDP4_CSS_ISO")).unwrap();
    assert_eq!(clear.len(), encrypted.len());
    assert_ne!(clear, encrypted);
    let mut expected = None;
    for (iso, supplied) in [(clear, false), (encrypted, true)] {
        let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
        let blocks = iso.len() / 2048;
        let backend = IsoBackend {
            iso,
            output: Arc::clone(&output),
            pending: None,
            unit_attention: false,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        let mut session = PlaybackSession::new(
            backend,
            PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING),
        );
        if supplied {
            let mut drive = DvdMmcDevice::probe(&mut session).unwrap();
            drive
                .configure_css(&format!("0-{blocks}:123456789a"), None, None)
                .unwrap();
            let (session, state) = drive.into_css_parts();
            session.retain_css_state(state).unwrap();
        }
        // The second pipeline opens a fresh device borrow but retains supplied
        // intervals. All output is from owned, project-generated streams.
        let mut previous_epoch = 0;
        for attempt in 0..2 {
            session.backend.deadline = Instant::now() + Duration::from_secs(60);
            let (returned, report) = run_pipeline(session);
            session = returned;
            assert_eq!(
                report
                    .unwrap_or_else(|error| panic!(
                        "supplied={supplied} attempt={attempt}: {error:?}"
                    ))
                    .decoded_frames,
                180
            );
            let mut observed = output.lock().unwrap();
            assert!(observed.video.unwrap().epoch > previous_epoch);
            previous_epoch = observed.video.unwrap().epoch;
            let actual = (observed.pictures.clone(), observed.pcm.clone());
            if let Some(expected) = &expected {
                assert_eq!(&actual, expected);
            } else {
                expected = Some(actual);
            }
            observed.pictures.clear();
            observed.pcm.clear();
            observed.frames = 0;
            observed.samples = 0;
            observed.audio_end = None;
            observed.last_pts = None;
        }
        assert!(session.css_state.is_some());
    }
}

#[test]
#[ignore = "requires project-generated DVDP4_MENU_ISO; no board access"]
fn generated_route_locations_reuse_reads_and_invalidate_on_media_change() {
    let iso = std::fs::read(std::env::var_os("DVDP4_MENU_ISO").expect("DVDP4_MENU_ISO")).unwrap();
    let output = Arc::new(std::sync::Mutex::new(SessionOutput::default()));
    let backend = IsoBackend {
        iso,
        output: Arc::clone(&output),
        pending: None,
        unit_attention: false,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let control =
        PlaybackControl::new(dvd_p4_player_core::presentation::ChapterSelection::BEGINNING);
    let mut session = PlaybackSession::new(backend, control);
    let (mut navigator, generation) = load_navigator(&mut session).unwrap();
    let route = resolve_navigation(&mut session, &mut navigator, generation, |nav| nav.start())
        .unwrap()
        .unwrap();
    let mut cache = playback_metadata::Cache::new();
    let mut counts = Vec::new();
    let mut previous = None;
    for attempt in 0..4 {
        if attempt == 2 {
            session.backend.unit_attention = true;
        } else if attempt == 3 {
            // A geometry change also invalidates addresses, even without UA.
            let length = session.backend.iso.len();
            session.backend.iso.resize(length + 2048, 0);
        }
        let before = output.lock().unwrap().drive_reads;
        let files = with_drive(&mut session, &mut cache, |udf, metadata| {
            let files = cached_route_vobs(udf, metadata, route.position.domain, &route.cells)?;
            let mut invalid = route.cells.clone();
            invalid[0].last_sector = dvd_p4_dvd_ifo::VobSector(u32::MAX);
            assert!(cached_route_vobs(udf, metadata, route.position.domain, &invalid).is_err());
            Ok(files)
        })
        .unwrap();
        if let Some(expected) = previous {
            assert_eq!(files, expected);
        }
        previous = Some(files);
        counts.push(output.lock().unwrap().drive_reads - before);
    }
    assert!(counts[0] > 0);
    assert_eq!(
        counts[1], 0,
        "same-disc route must need no filesystem reads"
    );
    assert_eq!(
        counts[2], counts[0],
        "unit attention must force fresh lookup"
    );
    assert_eq!(
        counts[3], counts[0],
        "capacity change must force fresh lookup"
    );
    assert_eq!(session.media_generation(), 1);
    // JumpTT 1 selects a different VOB domain on the generated disc.
    let title = navigator
        .activate([0x30, 2, 0, 0, 0, 1, 0, 0])
        .unwrap()
        .unwrap();
    let before = output.lock().unwrap().drive_reads;
    let title_files = with_drive(&mut session, &mut cache, |udf, metadata| {
        cached_route_vobs(udf, metadata, title.position.domain, &title.cells)
    })
    .unwrap();
    assert_ne!(
        Some(title_files),
        previous,
        "a new domain must resolve its own files"
    );
    assert!(output.lock().unwrap().drive_reads > before);
    eprintln!(
        "route lookup reads={counts:?}; metadata cache bytes={}",
        std::mem::size_of::<playback_metadata::Cache>()
    );
}

// Use the decoded synthetic gray picture above; no new media fixture is needed.
fn check_reserve_scheduling(frame: &FrameToSend) {
    let picture = |pts| {
        LinkCommand::Frame(FrameToSend {
            overlay: None,
            overlay_generation: None,
            captions: None,
            pts_90khz: pts,
            duration_90khz: frame.duration_90khz,
            layout: frame.layout,
            picture_flags: 0,
            data_len: frame.data_len,
            pooled: frame.pooled.clone(),
        })
    };
    let (sender, receiver) = mpsc::channel();
    drop(sender);
    for (reserve, credit, video_first) in [
        (None, 1, false),
        (Some(Duration::ZERO), 1, false),
        (Some(Duration::from_micros(63_999)), 1, false),
        (Some(Duration::from_millis(64)), 0, false),
        (Some(Duration::from_millis(64)), 1, true),
    ] {
        let mut pending = VecDeque::from([LinkCommand::AudioEnd, picture(1), picture(2)]);
        let first = next_link_command(&receiver, None, &mut pending, || (reserve, credit)).unwrap();
        assert_eq!(matches!(first, LinkCommand::Frame(_)), video_first);
        let mut pictures = Vec::new();
        if let LinkCommand::Frame(frame) = first {
            pictures.push(frame.pts_90khz);
        }
        while let Some(command) =
            next_link_command(&receiver, None, &mut pending, || (reserve, credit))
        {
            if let LinkCommand::Frame(frame) = command {
                pictures.push(frame.pts_90khz);
            }
        }
        assert_eq!(pictures, [1, 2]);
    }
    for barrier in [
        LinkCommand::Ac3Reset,
        LinkCommand::Ac3ClockSegment,
        LinkCommand::DtsReset,
    ] {
        let mut pending = VecDeque::from([LinkCommand::AudioEnd, barrier, picture(1)]);
        let state = || (Some(Duration::from_secs(1)), 1);
        assert!(matches!(
            next_link_command(&receiver, None, &mut pending, state),
            Some(LinkCommand::AudioEnd)
        ));
        assert!(link_order_barrier(
            &next_link_command(&receiver, None, &mut pending, state).unwrap()
        ));
        assert!(matches!(
            next_link_command(&receiver, None, &mut pending, state),
            Some(LinkCommand::Frame(_))
        ));
    }
}

#[test]
fn refill_audio_service_respects_input_wait_and_reset_order() {
    let backend = IsoBackend {
        unit_attention: false,
        iso: Vec::new(),
        output: Arc::default(),
        pending: None,
        deadline: Instant::now() + Duration::from_secs(1),
    };
    let mut session = PlaybackSession::new(
        backend,
        PlaybackControl::new(dvd_p4_companion_protocol::ChapterSelection::BEGINNING),
    );
    session.control.install_navigation_route(false).unwrap();
    let (sender, receiver) = mpsc::channel();
    let (returned, _) = mpsc::channel();
    let mut deferred = VecDeque::new();
    let mut av = AvState::default();
    let mut report = LinkReport::default();
    let waiting = AtomicBool::new(true);
    sender.send(LinkCommand::AudioEnd).unwrap();
    service_urgent_audio(
        &mut session,
        &receiver,
        &mut deferred,
        &mut av,
        &mut report,
        &returned,
        &waiting,
        false,
    )
    .unwrap();
    assert!(!av.audio_ended, "input starvation must win");
    waiting.store(false, Ordering::Release);
    deferred.push_back(LinkCommand::Ac3ClockSegment);
    service_urgent_audio(
        &mut session,
        &receiver,
        &mut deferred,
        &mut av,
        &mut report,
        &returned,
        &waiting,
        false,
    )
    .unwrap();
    assert!(!av.audio_ended, "must not cross a clock reset");
    assert!(matches!(
        deferred.pop_front(),
        Some(LinkCommand::Ac3ClockSegment)
    ));
    service_urgent_audio(
        &mut session,
        &receiver,
        &mut deferred,
        &mut av,
        &mut report,
        &returned,
        &waiting,
        false,
    )
    .unwrap();
    assert!(
        av.audio_ended,
        "deferred audio must run before another refill"
    );
    assert!(deferred.is_empty());
    let ac3 = LinkCommand::Ac3Packet {
        payload: vec![0; 2_048],
        pts_90khz: None,
        channels: 2,
    };
    assert!(!audio_receive_safe(&ac3, 26_111, 1));
    assert!(audio_receive_safe(&ac3, 26_112, 1));
    assert!(!audio_receive_safe(&ac3, u32::MAX, 0));
    assert!(!audio_receive_safe(&LinkCommand::AudioEnd, u32::MAX, 1));
}
