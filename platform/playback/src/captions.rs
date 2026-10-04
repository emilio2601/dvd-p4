//! DVD GOP user data associated with pictures before display-order delivery.
use dvd_p4_cea608::Packet;
use dvd_p4_mpeg2::{StartCode, StartCodeUnit, StartCodeUnitAssembler};
use std::{collections::VecDeque, io};
pub struct Extractor {
    units: StartCodeUnitAssembler,
    groups: VecDeque<(u64, Option<Packet>)>,
    before_picture: bool,
    disabled: bool,
}
impl Default for Extractor {
    fn default() -> Self {
        Self {
            units: StartCodeUnitAssembler::new(4 * 1024 * 1024),
            groups: VecDeque::new(),
            before_picture: false,
            disabled: false,
        }
    }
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
        self.units
            .push_selected_with_start_codes(
                bytes,
                |code| code == 0xb2,
                |unit| {
                    if result.is_ok() {
                        result = Self::unit(groups, before, unit);
                    }
                },
                start_code,
            )
            .map_err(|e| io::Error::other(format!("CC elementary stream {e:?}")))?;
        result
    }
    fn unit(
        groups: &mut VecDeque<(u64, Option<Packet>)>,
        before: &mut bool,
        unit: StartCodeUnit<'_>,
    ) -> io::Result<()> {
        match unit.start_code.code {
            0xb8 => {
                if groups.len() >= 64 {
                    return Err(io::Error::other("CC GOP queue exceeds 64"));
                }
                groups.push_back((unit.start_code.prefix_offset, None));
                *before = true;
            }
            0x00 => *before = false,
            0xb2 if *before => {
                if let Some(packet) = Packet::parse(unit.payload)
                    .map_err(|e| io::Error::other(format!("DVD CC packet {e:?}")))?
                {
                    let group = groups
                        .back_mut()
                        .ok_or_else(|| io::Error::other("CC without GOP"))?;
                    if group.1.is_some() {
                        return Err(io::Error::other("duplicate CC GOP packet"));
                    }
                    group.1 = Some(packet);
                }
            }
            _ => {}
        }
        Ok(())
    }
    /// Selects caption pairs for a picture in display order.
    /// # Errors
    /// Rejects unsupported picture timing and disables subsequent extraction.
    pub fn picture(
        &mut self,
        source: u64,
        temporal: u16,
        duration: u32,
    ) -> io::Result<[Option<[u8; 2]>; 2]> {
        while self.groups.len() > 1 && self.groups[1].0 < source {
            self.groups.pop_front();
        }
        let Some((offset, Some(packet))) = self.groups.front() else {
            return Ok([None; 2]);
        };
        if *offset >= source {
            return Ok([None; 2]);
        }
        if duration != 3003 {
            self.disabled = true;
            self.groups.clear();
            return Err(io::Error::other(
                "DVD CC currently requires 29.97 fps without repeated fields",
            ));
        }
        if temporal >= u16::from(packet.frames) {
            return Ok([None; 2]);
        }
        Ok(packet.frame(temporal))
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
mod tests {
    use super::*;
    #[test]
    fn extraction_survives_every_split_and_selects_display_index() {
        let bytes = [
            0, 0, 1, 0xb8, 0, 8, 0, 0x40, 0, 0, 1, 0xb2, 0x43, 0x43, 1, 0xf8, 0x84, 0xff, 0x94,
            0x20, 0xfe, 0x80, 0x80, 0xff, 0xc8, 0x49, 0xfe, 0x80, 0x80, 0, 0, 1, 0, 0, 0, 0, 0, 0,
            0, 1, 1,
        ];
        for split in 0..=bytes.len() {
            let mut e = Extractor::default();
            e.push(&bytes[..split]).unwrap();
            e.push(&bytes[split..]).unwrap();
            assert_eq!(e.picture(34, 1, 3003).unwrap()[0], Some([0xc8, 0x49]));
            assert_eq!(e.picture(34, 0, 3003).unwrap()[0], Some([0x94, 0x20]));
            assert!(e.picture(34, 0, 4504).is_err());
            // A later ordinary picture cannot restart a partially decoded service.
            e.push(&bytes).unwrap();
            assert_eq!(e.picture(34, 0, 3003).unwrap(), [None; 2]);
            assert_eq!(e.picture(34, 0, 4505).unwrap(), [None; 2]);
        }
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
        duration: u32,
        capture: impl FnOnce(&dvd_p4_cea608::Decoder) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        if self.disabled {
            return Ok(None);
        }
        let pairs = match self.extractor.picture(source, temporal, duration) {
            Ok(pairs) => pairs,
            Err(error) => {
                self.disabled = true;
                self.decoder = None;
                return Err(error);
            }
        };
        if self.decoder.is_none() && pairs.iter().flatten().any(|pair| *pair != [0x80; 2]) {
            self.decoder = Some((self.allocate)()?);
        }
        let Some(decoder) = &mut self.decoder else {
            return Ok(None);
        };
        for (field, pair) in pairs.into_iter().enumerate() {
            decoder.push(field, pair.unwrap_or([0x80; 2]));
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
            .push(&[
                0, 0, 1, 0xb8, 0, 8, 0, 0x40, 0, 0, 1, 0xb2, 0x43, 0x43, 1, 0xf8, 0x82, 0xff, 0x94,
                0x20, 0xfe, 0x80, 0x80, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1,
            ])
            .unwrap();
        let error = pipeline
            .picture_with(34, 0, 3003, |_| -> io::Result<()> {
                panic!("capture must not run without decoder storage")
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "platform storage exhausted");
        assert!(pipeline.decoder.is_none());
    }
}
