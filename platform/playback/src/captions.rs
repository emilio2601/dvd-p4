//! DVD GOP user data associated with pictures before display-order delivery.
use dvd_p4_cea608::{Field, Packet};
use dvd_p4_mpeg2::{
    PictureStructure, PresentationCadence, PresentationInfo, StartCode, StartCodeUnit,
    StartCodeUnitAssembler, parse_picture_coding_extension, parse_picture_header,
    parse_sequence_extension,
};
use std::{collections::VecDeque, io};
pub struct Extractor {
    units: StartCodeUnitAssembler,
    groups: VecDeque<Group>,
    before_picture: bool,
    progressive_sequence: Option<bool>,
    disabled: bool,
}
impl Default for Extractor {
    fn default() -> Self {
        Self {
            units: StartCodeUnitAssembler::new(4 * 1024 * 1024),
            groups: VecDeque::new(),
            before_picture: false,
            progressive_sequence: None,
            disabled: false,
        }
    }
}
struct Group {
    offset: u64,
    packet: Option<Packet>,
    fields: [u8; 1024],
    reference: Option<u16>,
    consumed: usize,
}
impl Extractor {
    /// Collects GOP caption packets from elementary video bytes.
    /// # Errors
    /// Rejects malformed data, duplicate packets, or queue overflow.
    pub fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.push_with_start_codes(bytes, |_| {})
    }

    /// Reports each elementary-stream start code while extracting captions.
    /// # Errors
    /// Rejects malformed data, duplicate packets, or queue overflow.
    pub fn push_with_start_codes(
        &mut self,
        bytes: &[u8],
        start_code: impl FnMut(StartCode),
    ) -> io::Result<()> {
        if self.disabled {
            return Ok(());
        }
        let mut result = Ok(());
        let groups = &mut self.groups;
        let before = &mut self.before_picture;
        let progressive = &mut self.progressive_sequence;
        let scan = self
            .units
            .push_selected_with_start_codes(
                bytes,
                |code| matches!(code, 0x00 | 0xb2 | 0xb5),
                |unit| {
                    if result.is_ok() {
                        result = Self::unit(groups, before, progressive, unit);
                    }
                },
                start_code,
            )
            .map_err(|e| io::Error::other(format!("CC elementary stream {e:?}")));
        let result = scan.and(result);
        if result.is_err() {
            self.disabled = true;
            self.groups.clear();
        }
        result
    }
    fn unit(
        groups: &mut VecDeque<Group>,
        before: &mut bool,
        progressive: &mut Option<bool>,
        unit: StartCodeUnit<'_>,
    ) -> io::Result<()> {
        match unit.start_code.code {
            0xb8 => {
                if groups.len() >= 64 {
                    return Err(io::Error::other("CC GOP queue exceeds 64"));
                }
                groups.push_back(Group {
                    offset: unit.start_code.prefix_offset,
                    packet: None,
                    fields: [0; 1024],
                    reference: None,
                    consumed: 0,
                });
                *before = true;
            }
            0x00 => {
                *before = false;
                if let Some(group) = groups.back_mut().filter(|group| group.packet.is_some()) {
                    group.reference = Some(
                        parse_picture_header(unit)
                            .map_err(|error| {
                                io::Error::other(format!("CC picture header {error:?}"))
                            })?
                            .temporal_reference,
                    );
                }
            }
            0xb5 if unit.payload.first().is_some_and(|byte| byte >> 4 == 1) => {
                *progressive = Some(
                    parse_sequence_extension(unit)
                        .map_err(|error| {
                            io::Error::other(format!("CC sequence extension {error:?}"))
                        })?
                        .progressive_sequence,
                );
            }
            0xb5 if unit.payload.first().is_some_and(|byte| byte >> 4 == 8) => {
                if let Some(group) = groups.back_mut().filter(|group| group.packet.is_some()) {
                    let reference = group
                        .reference
                        .take()
                        .ok_or_else(|| io::Error::other("CC coding extension without picture"))?;
                    let coding = parse_picture_coding_extension(unit).map_err(|error| {
                        io::Error::other(format!("CC picture coding {error:?}"))
                    })?;
                    let fields = if coding.picture_structure != PictureStructure::Frame {
                        1
                    } else if *progressive == Some(true) {
                        2 * (1 + u8::from(coding.flags.repeat_first_field())
                            * (1 + u8::from(coding.flags.top_field_first())))
                    } else {
                        2 + u8::from(coding.flags.repeat_first_field())
                    };
                    let slot = &mut group.fields[usize::from(reference)];
                    // Opposite field pictures can share a temporal reference.
                    if *slot != 0 && !(fields == 1 && *slot == 1) {
                        return Err(io::Error::other("duplicate CC picture timing"));
                    }
                    *slot += fields;
                }
            }
            0xb2 if *before => {
                if let Some(packet) = Packet::parse(unit.payload)
                    .map_err(|e| io::Error::other(format!("DVD CC packet {e:?}")))?
                {
                    let group = groups
                        .back_mut()
                        .ok_or_else(|| io::Error::other("CC without GOP"))?;
                    if group.packet.is_some() {
                        return Err(io::Error::other("duplicate CC GOP packet"));
                    }
                    group.packet = Some(packet);
                }
            }
            _ => {}
        }
        Ok(())
    }
    /// Selects field entries for a picture in display order, including skipped
    /// leading pictures. A partial seek GOP waits for the next complete GOP.
    /// # Errors
    /// Rejects unsupported picture timing and disables subsequent extraction.
    pub fn picture(
        &mut self,
        source: u64,
        temporal: u16,
        presentation: PresentationInfo,
    ) -> io::Result<&[Field]> {
        while self.groups.len() > 1 && self.groups[1].offset < source {
            self.groups.pop_front();
        }
        let Some(group) = self.groups.front_mut() else {
            return Ok(&[]);
        };
        let Some(packet) = &group.packet else {
            return Ok(&[]);
        };
        if group.offset >= source || self.disabled {
            return Ok(&[]);
        }
        let count = match presentation.cadence {
            PresentationCadence::InterlacedFields { count, .. } => count,
            PresentationCadence::ProgressiveFrames { count } => count.saturating_mul(2),
        };
        let duration = presentation.duration;
        if count == 0
            || count > 6
            || u64::from(duration.numerator) * 60_000
                != u64::from(duration.denominator) * 1001 * u64::from(count)
        {
            self.disabled = true;
            return Err(io::Error::other(
                "DVD CC requires the 59.94 Hz field timebase",
            ));
        }
        let preceding = group
            .fields
            .get(..usize::from(temporal))
            .ok_or_else(|| io::Error::other("CC temporal reference exceeds 1023"))?;
        if preceding.contains(&0) {
            return Ok(&[]);
        }
        let start: usize = preceding.iter().map(|&count| usize::from(count)).sum();
        let end = (start + usize::from(count)).min(packet.fields().len());
        let consumed = group.consumed.min(end);
        group.consumed = group.consumed.max(end);
        Ok(&packet.fields()[consumed..end])
    }
}

/// Complete displayed memories owned by one queued picture.
pub type CaptionScreens = Box<[dvd_p4_cea608::Screen; 4]>;

/// Copies all displayed memories.
/// # Errors
/// Returns an allocation error if snapshot storage cannot be reserved.
pub fn snapshot(decoder: &dvd_p4_cea608::Decoder) -> io::Result<CaptionScreens> {
    let mut screens = Vec::new();
    screens.try_reserve_exact(4).map_err(io::Error::other)?;
    for channel in 0..4 {
        let screen = decoder
            .screen(channel)
            .ok_or_else(|| io::Error::other("caption channel"))?;
        screens.push(*screen);
    }
    screens
        .into_boxed_slice()
        .try_into()
        .map_err(|_| io::Error::other("caption snapshot size"))
}

#[cfg(test)]
fn test_presentation(count: u8) -> PresentationInfo {
    PresentationInfo {
        cadence: PresentationCadence::InterlacedFields {
            first: dvd_p4_mpeg2::FieldParity::Top,
            count,
            progressive_frame: true,
        },
        duration: match count {
            2 => dvd_p4_mpeg2::PictureDuration {
                numerator: 1001,
                denominator: 30_000,
            },
            3 => dvd_p4_mpeg2::PictureDuration {
                numerator: 1001,
                denominator: 20_000,
            },
            _ => panic!("test cadence"),
        },
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const VIDEO: &[u8] = include_bytes!("../../../testdata/generated/captions/telecine.m2v");
    const REQUESTS: [(u64, u16, u8); 6] = [
        (55, 0, 3),
        (99, 1, 2),
        (121, 2, 3),
        (77, 3, 2),
        (179, 0, 2),
        (201, 1, 3),
    ];
    const WORDS: [(u8, [u8; 2]); 15] = [
        (0, [0x94, 0x29]),
        (1, [0x94, 0x29]),
        (0, [0xc8, 0x49]),
        (1, [0xc2, 0x4f]),
        (0, [0x94, 0x20]),
        (1, [0x94, 0x2c]),
        (0, [0xd9, 0x4f]),
        (1, [0x80, 0x80]),
        (0, [0x94, 0x2f]),
        (1, [0xc7, 0x4f]),
        (0, [0x94, 0x2c]),
        (1, [0x94, 0x2c]),
        (0, [0x94, 0x29]),
        (1, [0x80, 0x80]),
        (0, [0xd3, 0xd9]),
    ];
    #[test]
    fn telecine_field_words_follow_display_order_at_every_byte_split() {
        for split in 0..=VIDEO.len() {
            let mut extractor = Extractor::default();
            extractor.push(&VIDEO[..split]).unwrap();
            extractor.push(&VIDEO[split..]).unwrap();
            let mut at = 0;
            for (source, reference, count) in REQUESTS {
                let words: Vec<_> = extractor
                    .picture(source, reference, test_presentation(count))
                    .unwrap()
                    .iter()
                    .map(|field| (field.index, field.pair))
                    .collect();
                assert_eq!(words, WORDS[at..at + usize::from(count)], "split {split}");
                at += usize::from(count);
                assert!(
                    extractor
                        .picture(source, reference, test_presentation(count))
                        .unwrap()
                        .is_empty()
                );
            }
        }
    }
    #[test]
    fn skipped_leading_pictures_replay_commands_and_partial_seek_gop_waits() {
        let mut extractor = Extractor::default();
        extractor.push(VIDEO).unwrap();
        let words: Vec<_> = extractor
            .picture(121, 2, test_presentation(3))
            .unwrap()
            .iter()
            .map(|field| (field.index, field.pair))
            .collect();
        assert_eq!(words, WORDS[..8]);
        // Remove the first coded picture, as at a partial open-GOP seek anchor.
        let partial = [&VIDEO[..51], &VIDEO[73..]].concat();
        let mut extractor = Extractor::default();
        extractor.push(&partial).unwrap();
        assert!(
            extractor
                .picture(77, 1, test_presentation(2))
                .unwrap()
                .is_empty()
        );
        let words: Vec<_> = extractor
            .picture(157, 0, test_presentation(2))
            .unwrap()
            .iter()
            .map(|field| (field.index, field.pair))
            .collect();
        assert_eq!(words, WORDS[10..12]);
    }
    #[test]
    fn hidden_text_and_extra_field_restore_during_seek_preroll() {
        let mut pipeline = Pipeline::default();
        pipeline.push(VIDEO).unwrap();
        let expected = [
            ("HI", ""),
            ("HI", "BO"),
            ("HI", ""),
            ("YO", "GO"),
            ("", ""),
            ("SY", ""),
        ];
        for ((source, reference, count), (cc1, cc3)) in REQUESTS.into_iter().zip(expected) {
            // The engine calls this before the pre-roll presentation gate.
            let screens = pipeline
                .picture_with(source, reference, test_presentation(count), snapshot)
                .unwrap();
            let text = |channel: usize| {
                screens.as_ref().map_or(String::new(), |screens| {
                    screens[channel]
                        .iter()
                        .filter(|cell| cell.glyph != '\0')
                        .map(|cell| cell.glyph)
                        .collect::<String>()
                })
            };
            assert_eq!(text(0), cc1);
            assert_eq!(text(2), cc3);
        }
        let mut restart = Pipeline::default();
        restart.push(&VIDEO[139..]).unwrap();
        assert!(
            restart
                .picture_with(40, 0, test_presentation(2), snapshot)
                .unwrap()
                .is_none()
        );
        let restored = restart
            .picture_with(62, 1, test_presentation(3), snapshot)
            .unwrap()
            .unwrap();
        assert_eq!(restored[0][448].glyph, 'S');
        assert_eq!(restored[0][449].glyph, 'Y');
    }
    #[test]
    fn unsupported_field_timebase_disables_only_caption_extraction() {
        let mut extractor = Extractor::default();
        extractor.push(VIDEO).unwrap();
        let mut pal = test_presentation(2);
        pal.duration = dvd_p4_mpeg2::PictureDuration {
            numerator: 1,
            denominator: 25,
        };
        assert!(extractor.picture(55, 0, pal).is_err());
        assert!(
            extractor
                .picture(55, 0, test_presentation(3))
                .unwrap()
                .is_empty()
        );
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    #[test]
    fn snapshots_exclude_hidden_text_and_survive_later_commands() {
        let mut decoder = dvd_p4_cea608::Decoder::default();
        decoder.push(0, [0x94, 0x20]); // Resume caption loading.
        decoder.push(0, [0xc8, 0x49]); // HI with odd parity.
        let hidden = snapshot(&decoder).unwrap();
        assert!(hidden.iter().flatten().all(|cell| cell.glyph == '\0'));
        decoder.push(0, [0x94, 0x2f]); // End of caption swaps memories.
        let visible = snapshot(&decoder).unwrap();
        assert_eq!(visible[0][14 * 32].glyph, 'H');
        assert_eq!(visible[0][14 * 32 + 1].glyph, 'I');
        assert!(visible[1..].iter().flatten().all(|cell| cell.glyph == '\0'));
        decoder.push(0, [0x94, 0x2c]); // Erase displayed memory.
        assert!(
            snapshot(&decoder)
                .unwrap()
                .iter()
                .flatten()
                .all(|cell| cell.glyph == '\0')
        );
        assert_eq!(visible[0][14 * 32].glyph, 'H');
    }
}

/// Caption state owned by a playback engine. Extraction follows coded bytes;
/// command execution follows decoded picture display order.
pub struct Pipeline<S = Box<dvd_p4_cea608::Decoder>> {
    extractor: Extractor,
    decoder: Option<S>,
    allocate: fn() -> io::Result<S>,
    disabled: bool,
}
#[inline(never)]
#[allow(clippy::unnecessary_wraps)] // Same factory contract as fallible platform storage.
fn allocate_decoder() -> io::Result<Box<dvd_p4_cea608::Decoder>> {
    Ok(Box::default())
}
impl Default for Pipeline {
    fn default() -> Self {
        Self::with_decoder(allocate_decoder)
    }
}
impl<S: std::ops::DerefMut<Target = dvd_p4_cea608::Decoder>> Pipeline<S> {
    /// Supplies platform-owned caption decoder storage.
    #[must_use]
    pub fn with_decoder(allocate: fn() -> io::Result<S>) -> Self {
        Self {
            extractor: Extractor::default(),
            decoder: None,
            allocate,
            disabled: false,
        }
    }

    /// Clears displayed and hidden memories at a new presentation epoch.
    /// Coded-byte association remains valid for the current input position.
    pub fn clear_memories(&mut self) {
        self.decoder = None;
    }

    /// Starts new coded-byte associations without clearing caption memories.
    pub fn restart_input(&mut self) {
        self.extractor = Extractor::default();
    }

    /// Adds selected video bytes. A caption error disables this route only.
    /// # Errors
    /// Returns the first malformed caption stream error.
    pub fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.push_with_start_codes(bytes, |_| {})
    }

    /// Reports start codes to another video consumer in the same scan.
    /// # Errors
    /// Returns the first malformed caption stream error.
    pub fn push_with_start_codes(
        &mut self,
        bytes: &[u8],
        start_code: impl FnMut(StartCode),
    ) -> io::Result<()> {
        if self.disabled {
            return Ok(());
        }
        if let Err(error) = self.extractor.push_with_start_codes(bytes, start_code) {
            self.disabled = true;
            self.decoder = None;
            return Err(error);
        }
        Ok(())
    }

    /// Reports whether caption extraction stopped after an input error.
    #[must_use]
    pub const fn is_disabled(&self) -> bool {
        self.disabled
    }
    /// Executes one picture's caption commands before presentation or dropping.
    /// A missing snapshot means all displayed memories are blank.
    /// # Errors
    /// Rejects unsupported caption timing or an allocation failure.
    pub fn picture_with<T>(
        &mut self,
        source: u64,
        temporal: u16,
        presentation: PresentationInfo,
        capture: impl FnOnce(&dvd_p4_cea608::Decoder) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        if self.disabled {
            return Ok(None);
        }
        let fields = match self.extractor.picture(source, temporal, presentation) {
            Ok(fields) => fields,
            Err(error) => {
                self.disabled = true;
                self.decoder = None;
                return Err(error);
            }
        };
        if self.decoder.is_none() && fields.iter().any(|field| field.pair != [0x80; 2]) {
            self.decoder = Some((self.allocate)()?);
        }
        let Some(decoder) = &mut self.decoder else {
            return Ok(None);
        };
        for field in fields {
            decoder.push(usize::from(field.index), field.pair);
        }
        if (0..4)
            .filter_map(|channel| decoder.screen(channel))
            .flatten()
            .all(|cell| cell.glyph == '\0')
        {
            return Ok(None);
        }
        capture(decoder).map(Some)
    }
}

#[cfg(test)]
mod storage_tests {
    use super::*;
    use dvd_p4_mpeg_ps::VideoPtsAssociator;

    #[test]
    fn caption_start_codes_match_independent_pts_scan_at_every_split() {
        const VIDEO: &[u8] = &[
            0, 0, 1, 0xb3, 0x12, 0x34, 0, 0, 1, 0xb8, 0x56, 0, 0, 1, 0x00, 0x78, 0, 0, 1, 0x01,
            0x9a, 0, 0, 1, 0x00, 0xbc,
        ];
        for split in 0..=VIDEO.len() {
            let mut captions = Extractor::default();
            let mut shared = VideoPtsAssociator::<4>::new();
            let mut independent = VideoPtsAssociator::<4>::new();
            for (index, packet) in [&VIDEO[..split], &VIDEO[split..]].into_iter().enumerate() {
                let pts = (index == 0).then_some(90_000);
                shared.begin_packet(pts).unwrap();
                captions
                    .push_with_start_codes(packet, |code| {
                        shared.observe_start_code(code.prefix_offset, code.code);
                    })
                    .unwrap();
                shared.end_packet(packet).unwrap();
                independent.push_packet(pts, packet).unwrap();
            }
            for picture_start in [11, 21] {
                assert_eq!(
                    shared.take(picture_start),
                    independent.take(picture_start),
                    "split at byte {split}"
                );
            }
            assert_eq!(shared.elementary_offset(), VIDEO.len() as u64);
        }

        for split in 0..=16 {
            let mut captions = Extractor::default();
            let mut shared = VideoPtsAssociator::<4>::new();
            let mut independent = VideoPtsAssociator::<4>::new();
            for (packet, pts) in [
                (&VIDEO[..split], Some(90_000)),
                (&VIDEO[split..16], None),
                (&VIDEO[16..], Some(180_000)),
            ] {
                shared.begin_packet(pts).unwrap();
                captions
                    .push_with_start_codes(packet, |code| {
                        shared.observe_start_code(code.prefix_offset, code.code);
                    })
                    .unwrap();
                shared.end_packet(packet).unwrap();
                independent.push_packet(pts, packet).unwrap();
            }
            assert_eq!(shared.take(11), Some(90_000), "split at byte {split}");
            assert_eq!(shared.take(21), Some(180_000), "split at byte {split}");
            assert_eq!(independent.take(11), Some(90_000));
            assert_eq!(independent.take(21), Some(180_000));
        }
    }

    #[test]
    fn platform_decoder_allocation_failure_is_reported_without_capture() {
        let mut pipeline = Pipeline::with_decoder(|| {
            Err::<Box<dvd_p4_cea608::Decoder>, _>(io::Error::other("platform storage exhausted"))
        });
        pipeline
            .push(include_bytes!(
                "../../../testdata/generated/captions/telecine.m2v"
            ))
            .unwrap();
        let error = pipeline
            .picture_with(55, 0, test_presentation(3), |_| -> io::Result<()> {
                panic!("capture must not run without decoder storage")
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "platform storage exhausted");
        assert!(pipeline.decoder.is_none());
    }
}
