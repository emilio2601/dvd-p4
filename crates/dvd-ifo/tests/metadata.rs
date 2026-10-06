//! Synthetic metadata from literal offsets in the public IFO descriptions.
//! No production constants, encoders, tables, or fixture media are used.
use dvd_p4_dvd_ifo::{Chapter, ErrorKind, TitleSet, VideoManager, VobSector};

fn word(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
}
fn dword(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn manager() -> Vec<u8> {
    let mut b = vec![0; 4096];
    b[..12].copy_from_slice(b"DVDVIDEO-VMG");
    dword(&mut b, 28, 1);
    dword(&mut b, 128, 511);
    word(&mut b, 62, 2);
    dword(&mut b, 196, 1);
    word(&mut b, 2048, 2);
    dword(&mut b, 2052, 31);
    b[2056..2068].copy_from_slice(&[0, 1, 0, 2, 0, 0, 2, 1, 0, 0, 0, 90]);
    b[2068..2080].copy_from_slice(&[0, 1, 0, 1, 0, 0, 2, 2, 0, 0, 0, 90]);
    b
}

fn title_set() -> Vec<u8> {
    let mut b = vec![0; 8192];
    b[..12].copy_from_slice(b"DVDVIDEO-VTS");
    dword(&mut b, 28, 3);
    dword(&mut b, 128, 1023);
    dword(&mut b, 200, 1);
    dword(&mut b, 204, 2);
    // Two local titles. Title 1 traverses two PGCs; title 2 shares PGC 1.
    word(&mut b, 2048, 2);
    dword(&mut b, 2052, 27);
    dword(&mut b, 2056, 16);
    dword(&mut b, 2060, 24);
    b[2064..2076].copy_from_slice(&[0, 1, 0, 1, 0, 2, 0, 1, 0, 1, 0, 2]);
    word(&mut b, 4096, 2);
    dword(&mut b, 4100, 651);
    dword(&mut b, 4108, 32);
    dword(&mut b, 4116, 384);
    // PGC 1: two programs, two cells, one opaque post command.
    b[4130..4132].copy_from_slice(&[2, 2]);
    word(&mut b, 4356, 236);
    word(&mut b, 4358, 252);
    word(&mut b, 4360, 256);
    word(&mut b, 4362, 304);
    word(&mut b, 4366, 1);
    word(&mut b, 4370, 15);
    b[4372..4380].copy_from_slice(&[0xff; 8]);
    b[4380..4382].copy_from_slice(&[1, 2]);
    dword(&mut b, 4392, 10);
    dword(&mut b, 4400, 10);
    dword(&mut b, 4404, 19);
    dword(&mut b, 4416, 20);
    dword(&mut b, 4424, 30);
    dword(&mut b, 4428, 39);
    b[4432..4440].copy_from_slice(&[0, 5, 0, 1, 0, 5, 0, 2]);
    // PGC 2: one program, one cell, no commands.
    b[4482..4484].copy_from_slice(&[1, 1]);
    word(&mut b, 4710, 236);
    word(&mut b, 4712, 240);
    word(&mut b, 4714, 264);
    b[4716] = 1;
    dword(&mut b, 4728, 50);
    dword(&mut b, 4736, 50);
    dword(&mut b, 4740, 59);
    b[4744..4748].copy_from_slice(&[0, 6, 0, 1]);
    b
}

#[test]
fn optional_time_maps_supply_bounded_sector_hints() {
    let mut bytes = title_set();
    let set = TitleSet::parse(&bytes).unwrap();
    assert!(set.time_map(1).unwrap().is_none());
    dword(&mut bytes, 0xd4, 3);
    word(&mut bytes, 6144, 2);
    dword(&mut bytes, 6148, 35);
    dword(&mut bytes, 6152, 16);
    dword(&mut bytes, 6156, 32);
    bytes[6160] = 3;
    word(&mut bytes, 6162, 3);
    dword(&mut bytes, 6164, 12);
    dword(&mut bytes, 6168, 24);
    dword(&mut bytes, 6172, 0x8000_0023);
    let set = TitleSet::parse(&bytes).unwrap();
    let map = set.time_map(1).unwrap().unwrap();
    assert_eq!(map.unit_seconds(), 3);
    assert_eq!(map.entry_count(), 3);
    assert_eq!(map.sector_before(5 * 90_000), None);
    assert_eq!(
        map.sector_before(6 * 90_000),
        Some((VobSector(12), 3 * 90_000))
    );
    assert_eq!(
        map.sector_before(9 * 90_000),
        Some((VobSector(24), 6 * 90_000))
    );
    assert_eq!(map.local_sectors_per_second(4 * 90_000), Some(4));
    assert_eq!(map.local_sectors_per_second(9 * 90_000), None);
    assert!(set.time_map(2).unwrap().is_none());
    dword(&mut bytes, 6168, 12);
    assert_eq!(
        TitleSet::parse(&bytes)
            .unwrap()
            .time_map(1)
            .unwrap_err()
            .kind,
        ErrorKind::SectorRange
    );
}

#[test]
fn title_video_caption_flags_gate_local_seek() {
    let mut vts = title_set();
    assert!(!TitleSet::parse(&vts).unwrap().has_declared_captions());
    for flag in [0x40, 0x80] {
        vts[0x201] = flag;
        assert!(TitleSet::parse(&vts).unwrap().has_declared_captions());
    }
}

#[test]
fn resolves_multiple_titles_pgcs_and_shared_programs() {
    let vmg = manager();
    let manager = VideoManager::parse(&vmg).unwrap();
    assert_eq!(manager.title_count(), 2);
    assert_eq!(manager.title_set_count(), 2);
    assert_eq!(manager.title(1).unwrap().title_set, 2);
    assert_eq!(manager.title(2).unwrap().title_in_set, 2);
    let vts = title_set();
    let set = TitleSet::parse(&vts).unwrap();
    assert_eq!(set.title_count(), 2);
    assert_eq!(set.pgc_count(), 2);
    assert_eq!(set.chapter_count(1).unwrap(), 2);
    assert_eq!(set.chapter_count(2).unwrap(), 1);
    assert_eq!(set.chapter(1, 2).unwrap(), Chapter { pgc: 2, program: 1 });
    assert_eq!(set.chapter(2, 1).unwrap(), Chapter { pgc: 1, program: 2 });
    let pgc = set.pgc(1).unwrap();
    assert_eq!(pgc.command_counts().unwrap(), [0, 1, 0]);
    assert_eq!(pgc.program_cell(2).unwrap(), 2);
    let cell = pgc.cell(2).unwrap();
    assert_eq!(
        (cell.first_sector, cell.last_sector),
        (VobSector(20), VobSector(39))
    );
    assert_eq!((cell.vob_id, cell.cell_id), (5, 2));
    assert_eq!(
        set.pgc(2).unwrap().cell(1).unwrap().last_sector,
        VobSector(59)
    );
    assert_eq!(set.pgc(2).unwrap().command_counts().unwrap(), [0; 3]);
}

#[test]
fn rejects_every_truncated_file_without_a_panic() {
    let vmg = manager();
    for end in 0..vmg.len() {
        assert!(VideoManager::parse(&vmg[..end]).is_err());
    }
    let vts = title_set();
    for end in 0..vts.len() {
        assert!(TitleSet::parse(&vts[..end]).is_err());
    }
}

#[test]
fn rejects_invalid_public_indices() {
    let bytes = manager();
    let vmg = VideoManager::parse(&bytes).unwrap();
    for n in [0, 3, u16::MAX] {
        assert!(vmg.title(n).is_err());
    }
    let bytes = title_set();
    let vts = TitleSet::parse(&bytes).unwrap();
    for n in [0, 3, u16::MAX] {
        assert!(vts.chapter_count(n).is_err());
        assert!(vts.pgc(n).is_err());
        assert!(vts.chapter(1, n).is_err());
        assert!(vts.pgc(1).unwrap().program_cell(n).is_err());
        assert!(vts.pgc(1).unwrap().cell(n).is_err());
    }
}

#[test]
fn rejects_bad_signature_counts_and_title_set_references() {
    for (at, value, kind) in [
        (0, b'X', ErrorKind::Signature),
        (2049, 0, ErrorKind::Count),
        (2057, 0, ErrorKind::Count),
        (2062, 3, ErrorKind::Reference),
        (2063, 0, ErrorKind::Reference),
    ] {
        let mut bytes = manager();
        bytes[at] = value;
        assert_eq!(VideoManager::parse(&bytes).unwrap_err().kind, kind);
    }
}

#[test]
fn rejects_bad_file_and_table_addresses() {
    for (at, value) in [
        (28, u32::MAX),
        (128, 100),
        (128, u32::MAX),
        (200, 0),
        (200, u32::MAX),
        (204, 1),
        (2052, u32::MAX),
        (2052, 6),
        (2056, 8),
        (2060, 16),
        (2060, 100),
        (4108, 16),
        (4116, 32),
        (4100, 40),
    ] {
        let mut bytes = title_set();
        dword(&mut bytes, at, value);
        assert!(
            TitleSet::parse(&bytes).is_err(),
            "offset {at} value {value}"
        );
    }
}

#[test]
fn rejects_bad_cross_references_maps_and_command_storage() {
    for (at, value) in [
        (2064, 0),
        (2068, 3),
        (2074, 3),
        (4358, 0),
        (4358, 235),
        (4360, 252),
        (4362, 65535),
        (4366, 129),
        (4370, 14),
        (4356, 256),
    ] {
        let mut bytes = title_set();
        word(&mut bytes, at, value);
        assert!(
            TitleSet::parse(&bytes).is_err(),
            "offset {at} value {value}"
        );
    }
    for (at, value) in [
        (4130, 0),
        (4131, 1),
        (4380, 2),
        (4381, 1),
        (4381, 3),
        (4387, 1),
        (4435, 0),
        (4433, 0),
    ] {
        let mut bytes = title_set();
        bytes[at] = value;
        assert!(
            TitleSet::parse(&bytes).is_err(),
            "offset {at} value {value}"
        );
    }
}

#[test]
fn reports_absolute_offset_for_invalid_sector_range() {
    let mut bytes = title_set();
    dword(&mut bytes, 4404, 9);
    let error = TitleSet::parse(&bytes).unwrap_err();
    assert_eq!(error.kind, ErrorKind::SectorRange);
    assert_eq!(error.offset, 4392);
}

#[test]
fn excludes_bytes_past_declared_table_end() {
    let mut bytes = title_set();
    // Cell 2's position exists in the file, but not within this PGC's declared span.
    dword(&mut bytes, 4116, 310);
    assert!(TitleSet::parse(&bytes).is_err());
    // A chapter record cannot consume the next title's bytes.
    let mut bytes = title_set();
    dword(&mut bytes, 2060, 22);
    assert!(TitleSet::parse(&bytes).is_err());
}

#[test]
fn keeps_navigation_flags_as_metadata() {
    let mut bytes = title_set();
    bytes[4384] = 0x50; // Angle block; metadata inspection does not select an angle.
    bytes[4386] = 255;
    bytes[4290] = 0x81;
    bytes[4291] = 255;
    let pgc = TitleSet::parse(&bytes).unwrap().pgc(1).unwrap();
    assert_eq!(pgc.playback_mode(), 0x81);
    assert_eq!(pgc.still_seconds(), 255);
    assert_eq!(pgc.cell(1).unwrap().category, 0x5000);
    assert_eq!(pgc.cell(1).unwrap().still_seconds, 255);
}

#[test]
fn mutated_metadata_never_panics() {
    let mut bytes = title_set();
    for at in 0..bytes.len() {
        let original = bytes[at];
        for value in [0, 255] {
            bytes[at] = value;
            if let Ok(set) = TitleSet::parse(&bytes) {
                for n in 1..=set.title_count() {
                    for c in 1..=set.chapter_count(n).unwrap() {
                        let chapter = set.chapter(n, c).unwrap();
                        let pgc = set.pgc(chapter.pgc).unwrap();
                        let cell = pgc.program_cell(chapter.program).unwrap();
                        pgc.cell(u16::from(cell)).unwrap();
                    }
                }
            }
        }
        bytes[at] = original;
    }
    let mut bytes = manager();
    for at in 0..bytes.len() {
        let original = bytes[at];
        bytes[at] = 255;
        if let Ok(manager) = VideoManager::parse(&bytes) {
            for title in 1..=manager.title_count() {
                manager.title(title).unwrap();
            }
        }
        bytes[at] = original;
    }
}

fn sequential_set() -> Vec<u8> {
    let mut bytes = title_set();
    // Title 1 now uses both programs of PGC 1.
    word(&mut bytes, 2068, 1);
    word(&mut bytes, 2070, 2);
    bytes[4372..4380].copy_from_slice(&[0x30, 1, 0, 0, 0, 0, 0, 0]);
    bytes[512] = 0x40;
    word(&mut bytes, 514, 1);
    bytes[516..518].copy_from_slice(&[0x80, 1]);
    word(&mut bytes, 4140, 0x8000);
    bytes
}

fn sequential_title() -> dvd_p4_dvd_ifo::Title {
    dvd_p4_dvd_ifo::Title {
        playback_flags: 0x3c,
        angles: 1,
        chapters: 2,
        title_set: 2,
        title_in_set: 1,
    }
}

#[test]
fn chapter_selection_obeys_inclusive_end_and_default_title_end() {
    use dvd_p4_dvd_ifo::LinearTitle;
    let bytes = sequential_set();
    let set = TitleSet::parse(&bytes).unwrap();
    for (start, end, first_cell, last_cell) in
        [(1, Some(1), 1, 1), (1, None, 1, 2), (2, None, 2, 2)]
    {
        let route = LinearTitle::select(sequential_title(), set, start, end).unwrap();
        assert_eq!(
            (route.first_cell(), route.last_cell()),
            (first_cell, last_cell)
        );
        assert_eq!(route.pgc_number(), 1);
        assert!(route.cell(first_cell - 1).is_err());
        assert!(route.cell(last_cell + 1).is_err());
        assert_eq!(
            route.cell(first_cell).unwrap().first_sector.0,
            if first_cell == 1 { 10 } else { 20 }
        );
    }
    for (start, end) in [(0, None), (3, None), (2, Some(1)), (1, Some(3))] {
        assert!(LinearTitle::select(sequential_title(), set, start, end).is_err());
    }
}

#[test]
fn selection_rejects_unsupported_navigation_before_reading_media() {
    use dvd_p4_dvd_ifo::{LinearTitle, SelectionError};
    for (offset, byte, expected) in [
        (4372, 0xff, SelectionError::NavigationCommands),
        (4373, 0x81, SelectionError::NavigationCommands), // Conditional Exit is not unconditional Exit.
        (4291, 1, SelectionError::StillOrShuffle),
        (4290, 255, SelectionError::StillOrShuffle),
        (4285, 1, SelectionError::ProgramChainLinks),
        (4384, 0x50, SelectionError::CellNavigation),
        (4384, 4, SelectionError::CellNavigation),
        (4386, 1, SelectionError::CellNavigation),
        (4408, 2, SelectionError::ClockDiscontinuity),
        (512, 0, SelectionError::StreamAttributes),
        (517, 0xc1, SelectionError::StreamAttributes),
        (597, 33, SelectionError::StreamAttributes),
        (4140, 0x88, SelectionError::StreamAttributes),
    ] {
        let mut bytes = sequential_set();
        bytes[offset] = byte;
        let set = TitleSet::parse(&bytes).unwrap();
        assert_eq!(
            LinearTitle::select(sequential_title(), set, 1, None).unwrap_err(),
            expected,
            "offset {offset}"
        );
    }
    let bytes = sequential_set();
    let set = TitleSet::parse(&bytes).unwrap();
    let mut title = sequential_title();
    title.angles = 2;
    assert_eq!(
        LinearTitle::select(title, set, 1, None).unwrap_err(),
        SelectionError::NonSequentialTitle
    );
    title = sequential_title();
    title.playback_flags |= 0x40;
    assert_eq!(
        LinearTitle::select(title, set, 1, None).unwrap_err(),
        SelectionError::NonSequentialTitle
    );
    title = sequential_title();
    title.chapters = 1;
    assert_eq!(
        LinearTitle::select(title, set, 1, None).unwrap_err(),
        SelectionError::ChapterCount
    );
}

#[test]
fn dvd_lpcm_attributes_accept_supported_rates_widths_and_channels() {
    use dvd_p4_dvd_ifo::{LinearTitle, LpcmAttributes};
    for (format, rate, bits, channels) in [
        (0x41, 48_000, 20, 2),
        (0x81, 48_000, 24, 2),
        (0x11, 96_000, 16, 2),
        (0x51, 96_000, 20, 2),
        (0x91, 96_000, 24, 2),
        (0x05, 48_000, 16, 6),
        (0x07, 48_000, 16, 8),
    ] {
        let mut bytes = sequential_set();
        bytes[517] = format;
        let set = TitleSet::parse(&bytes).unwrap();
        let audio = LinearTitle::select(sequential_title(), set, 1, None)
            .unwrap()
            .audio()
            .unwrap();
        assert_eq!(audio.channels, channels);
        assert_eq!(
            audio.lpcm,
            Some(LpcmAttributes {
                sample_rate_hz: rate,
                bits_per_sample: bits,
            })
        );
    }
}

#[test]
fn selection_rejects_cross_pgc_or_repeated_chapters() {
    use dvd_p4_dvd_ifo::{LinearTitle, SelectionError};
    for (pgc, program, expected) in [
        (2, 1, SelectionError::MultipleProgramChains),
        (1, 1, SelectionError::ChapterOrder),
    ] {
        let mut bytes = sequential_set();
        word(&mut bytes, 2068, pgc);
        word(&mut bytes, 2070, program);
        let set = TitleSet::parse(&bytes).unwrap();
        assert_eq!(
            LinearTitle::select(sequential_title(), set, 1, None).unwrap_err(),
            expected
        );
    }
}

#[test]
fn selection_allows_gaps_but_not_overlap_or_later_clock_reset() {
    use dvd_p4_dvd_ifo::{LinearTitle, SelectionError};
    let mut bytes = sequential_set();
    dword(&mut bytes, 4416, 25); // A physical gap does not change PGC cell order.
    assert!(
        LinearTitle::select(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            1,
            None
        )
        .is_ok()
    );
    dword(&mut bytes, 4416, 19);
    assert_eq!(
        LinearTitle::select(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            1,
            None
        )
        .unwrap_err(),
        SelectionError::CellOrder
    );
    let mut bytes = sequential_set();
    bytes[4408] = 2;
    // Starting here has fresh decoder clocks; crossing this cell does not.
    assert!(
        LinearTitle::select(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            2,
            None
        )
        .is_ok()
    );
    assert_eq!(
        LinearTitle::select(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            1,
            None
        )
        .unwrap_err(),
        SelectionError::ClockDiscontinuity
    );
}

#[test]
fn audio_selection_uses_pgc_mapping_and_selected_attributes() {
    use dvd_p4_dvd_ifo::{AudioCodec, LinearTitle, SelectionError};
    let mut bytes = sequential_set();
    word(&mut bytes, 514, 2);
    bytes[524..526].copy_from_slice(&[0, 0xc5]); // AC-3: upper bits are not LPCM width.
    word(&mut bytes, 4142, 0x8300); // physical substream 3
    let set = TitleSet::parse(&bytes).unwrap();
    let first = LinearTitle::select(sequential_title(), set, 1, None)
        .unwrap()
        .audio()
        .unwrap();
    assert_eq!(first.codec, AudioCodec::Lpcm);
    assert_eq!(first.substream_id(), 0xa0);
    let second = LinearTitle::select_audio(sequential_title(), set, 1, None, 2)
        .unwrap()
        .audio()
        .unwrap();
    assert_eq!(second.codec, AudioCodec::Ac3);
    assert_eq!(second.substream_id(), 0x83);
    assert_eq!(second.channels, 6);
    for number in [0, 3, 9] {
        assert_eq!(
            LinearTitle::select_audio(sequential_title(), set, 1, None, number).unwrap_err(),
            SelectionError::AudioSelection
        );
    }
    word(&mut bytes, 4142, 0);
    assert_eq!(
        LinearTitle::select_audio(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            1,
            None,
            2
        )
        .unwrap_err(),
        SelectionError::AudioSelection
    );
}

#[test]
fn dts_audio_selection_maps_the_physical_substream() {
    use dvd_p4_dvd_ifo::{AudioCodec, LinearTitle, SelectionError};
    let mut bytes = sequential_set();
    bytes[516..518].copy_from_slice(&[0xc0, 5]); // DTS, six channels.
    word(&mut bytes, 4140, 0x8500); // Physical DTS stream five.
    let set = TitleSet::parse(&bytes).unwrap();
    let stream = LinearTitle::select(sequential_title(), set, 1, None)
        .unwrap()
        .audio()
        .unwrap();
    assert_eq!(stream.codec, AudioCodec::Dts);
    assert_eq!(stream.channels, 6);
    assert_eq!(stream.substream_id(), 0x8d);

    for (field, channels) in [(6, 7), (7, 8)] {
        bytes[517] = field;
        let set = TitleSet::parse(&bytes).unwrap();
        let stream = LinearTitle::select(sequential_title(), set, 1, None)
            .unwrap()
            .audio()
            .unwrap();
        assert_eq!(stream.codec, AudioCodec::Dts);
        assert_eq!(stream.channels, channels);
    }

    bytes[516] = 0xe0; // Reserved coding mode.
    assert_eq!(
        LinearTitle::select(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            1,
            None,
        )
        .unwrap_err(),
        SelectionError::StreamAttributes
    );
}

#[test]
fn mpeg_layer_two_selection_maps_the_pes_stream() {
    use dvd_p4_dvd_ifo::{AudioCodec, LinearTitle, SelectionError};
    let mut bytes = sequential_set();
    bytes[516..518].copy_from_slice(&[0x40, 1]); // MPEG-1, 48 kHz, two channels.
    word(&mut bytes, 4140, 0x8300); // Physical MPEG audio stream three.
    let stream = LinearTitle::select(
        sequential_title(),
        TitleSet::parse(&bytes).unwrap(),
        1,
        None,
    )
    .unwrap()
    .audio()
    .unwrap();
    assert_eq!(stream.codec, AudioCodec::Mp2);
    assert_eq!(stream.channels, 2);
    assert_eq!(stream.substream_id(), 0xc3);

    bytes[517] = 0x41; // 44.1 kHz is outside DVD playback output.
    assert_eq!(
        LinearTitle::select(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            1,
            None
        )
        .unwrap_err(),
        SelectionError::StreamAttributes
    );
    bytes[516..518].copy_from_slice(&[0x60, 1]); // MPEG-2 extension is unsupported.
    assert_eq!(
        LinearTitle::select(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            1,
            None
        )
        .unwrap_err(),
        SelectionError::StreamAttributes
    );
}

#[test]
fn audio_track_language_requires_a_declared_lowercase_code() {
    use dvd_p4_dvd_ifo::LinearTitle;
    for (attribute, code, expected) in [
        (0x84, *b"en", Some(*b"en")),
        (0x80, *b"en", None),
        (0x84, *b"EN", None),
        (0x84, [0, 0], None),
    ] {
        let mut bytes = sequential_set();
        bytes[516] = attribute;
        bytes[518..520].copy_from_slice(&code);
        let set = TitleSet::parse(&bytes).unwrap();
        let route = LinearTitle::select(sequential_title(), set, 1, None).unwrap();
        assert_eq!(route.audio_track(set, 1).unwrap().1, expected);
        assert!(route.audio_track(set, 2).is_err());
    }
}

#[test]
fn subtitle_attributes_and_native_stream_mapping() {
    let mut b = title_set();
    word(&mut b, 0x254, 2);
    b[0x256..0x25c].copy_from_slice(&[1, 0, b'e', b'n', 0, 1]);
    b[0x25c..0x262].copy_from_slice(&[1, 0, b'f', b'r', 0, 5]);
    b[4128 + 0x1c..4128 + 0x20].copy_from_slice(&[0x83, 7, 9, 11]);
    let vts = TitleSet::parse(&b).unwrap();
    assert_eq!(vts.subtitle_count().unwrap(), 2);
    assert_eq!(vts.subtitle(0).unwrap().language, Some(*b"en"));
    assert_eq!(vts.subtitle(1).unwrap().extension, 5);
    assert!(vts.subtitle(2).is_err());
    let pgc = vts.pgc(1).unwrap();
    assert_eq!(
        pgc.subpicture(0, dvd_p4_dvd_ifo::Aspect::Standard).unwrap(),
        Some(3)
    );
    assert_eq!(
        pgc.subpicture(0, dvd_p4_dvd_ifo::Aspect::Wide).unwrap(),
        Some(7)
    );
    assert_eq!(
        pgc.subpicture(1, dvd_p4_dvd_ifo::Aspect::Wide).unwrap(),
        None
    );
    word(&mut b, 0x254, 33);
    assert!(TitleSet::parse(&b).unwrap().subtitle_count().is_err());
    word(&mut b, 0x254, 2);
    b[0x256] = 0x20;
    assert!(TitleSet::parse(&b).unwrap().subtitle(0).is_err());
}

#[test]
fn linear_subtitles_use_declared_tracks_native_aspect_and_pgc_palette() {
    use dvd_p4_dvd_ifo::{LinearTitle, SelectionError};
    for (video, physical) in [(0x40, 3), (0x4c, 7)] {
        let mut bytes = sequential_set();
        bytes[0x200] = video;
        word(&mut bytes, 0x254, 2);
        bytes[0x256..0x25c].copy_from_slice(&[1, 0, b'e', b'n', 0, 1]);
        bytes[4128 + 0x1c..4128 + 0x20].copy_from_slice(&[0x83, 7, 9, 11]);
        bytes[4128 + 0xa4..4128 + 0xa8].copy_from_slice(&[0, 235, 128, 128]);
        let set = TitleSet::parse(&bytes).unwrap();
        let route = LinearTitle::select(sequential_title(), set, 1, None).unwrap();
        let stream = route.subtitle_track(set, 1).unwrap();
        assert_eq!(stream.stream_number, physical);
        assert_eq!(stream.language, Some(*b"en"));
        assert_eq!(route.subtitle_palette()[0], 0x00eb_8080);
        assert_eq!(
            route.subtitle_track(set, 2),
            Err(SelectionError::SubtitleSelection)
        );
        for track in [0, 33, u16::MAX] {
            assert_eq!(
                route.subtitle_track(set, track),
                Err(SelectionError::SubtitleSelection)
            );
        }
        assert!(route.subtitle_track(set, 3).is_err());
    }
    let mut bytes = sequential_set();
    word(&mut bytes, 0x254, 1);
    bytes[0x256] = 0x20; // Unsupported subtitle coding mode.
    bytes[4128 + 0x1c] = 0x80;
    let set = TitleSet::parse(&bytes).unwrap();
    let route = LinearTitle::select(sequential_title(), set, 1, None).unwrap();
    assert!(route.subtitle_track(set, 1).is_err());
}

#[test]
fn silent_linear_route_has_no_selected_audio_but_keeps_stream_validation() {
    use dvd_p4_dvd_ifo::{LinearTitle, SelectionError};
    let mut bytes = sequential_set();
    word(&mut bytes, 514, 0);
    let set = TitleSet::parse(&bytes).unwrap();
    let route = LinearTitle::select(sequential_title(), set, 1, None).unwrap();
    assert_eq!(route.audio(), None);
    assert_eq!(
        route.audio_track(set, 1),
        Err(SelectionError::AudioSelection)
    );
    bytes[512] = 0;
    assert_eq!(
        LinearTitle::select(
            sequential_title(),
            TitleSet::parse(&bytes).unwrap(),
            1,
            None
        )
        .unwrap_err(),
        SelectionError::StreamAttributes
    );
}
