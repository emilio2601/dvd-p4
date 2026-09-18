//! DVD GOP user data associated with pictures before display-order delivery.
use dvd_p4_cea608::Packet;
use dvd_p4_mpeg2::{StartCodeUnit, StartCodeUnitAssembler};
use std::{collections::VecDeque, io};
pub(crate) struct Extractor {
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
    pub fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.disabled {
            return Ok(());
        }
        let mut result = Ok(());
        let groups = &mut self.groups;
        let before = &mut self.before_picture;
        self.units
            .push(bytes, |unit| {
                if result.is_ok() {
                    result = Self::unit(groups, before, unit);
                }
            })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dvd_decode::{self, Observer},
        dvd_navigation::Navigator,
    };
    use dvd_p4_host::HostDecodedFrame;
    use dvd_p4_player_core::VideoTimestamp;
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
    #[test]
    #[ignore = "requires generated caption disc: DVDP4_CC_ISO"]
    fn generated_caption_disc_reorders_and_reconstructs() {
        struct Capture {
            decoder: dvd_p4_cea608::Decoder,
            frames: usize,
            first: Option<u64>,
            b_pictures: usize,
        }
        impl Observer for Capture {
            fn captions(&mut self, pairs: [Option<[u8; 2]>; 2]) {
                for (field, pair) in pairs.into_iter().enumerate() {
                    if let Some(pair) = pair {
                        self.decoder.push(field, pair);
                    }
                }
            }
            fn video(
                &mut self,
                frame: HostDecodedFrame,
                pts: VideoTimestamp,
                _: u16,
            ) -> io::Result<()> {
                let first = *self.first.get_or_insert(pts.pts_90khz);
                assert_eq!(pts.pts_90khz, first + self.frames as u64 * 3003);
                let screens = self.decoder.screens();
                let row = |channel: usize, row: usize| {
                    screens[channel][row * 32..row * 32 + 32]
                        .iter()
                        .map(|c| c.glyph)
                        .collect::<String>()
                };
                if self.frames == 8 {
                    assert_eq!(screens[0], [dvd_p4_cea608::Cell::EMPTY; 480]);
                }
                if self.frames == 9 {
                    assert!(row(0, 14).starts_with("CC1 Pop-on"));
                }
                if self.frames == 45 {
                    assert!(row(1, 14).starts_with("CC2 Alternate"));
                    assert!(row(2, 14).starts_with("CC3 Field two"));
                    assert!(row(3, 14).starts_with("CC4 Alternate"));
                }
                if self.frames == 64 {
                    assert!(row(0, 13).starts_with("RU"));
                    assert!(row(0, 14).starts_with("UP"));
                }
                if self.frames == 104 {
                    assert!(row(0, 0).starts_with("PAINT"));
                }
                if self.frames == 160 {
                    assert_eq!(screens[0], [dvd_p4_cea608::Cell::EMPTY; 480]);
                }
                if frame.syntax.first_picture().header.coding_type
                    == dvd_p4_mpeg2::PictureCodingType::B
                {
                    self.b_pictures += 1;
                }
                self.frames += 1;
                Ok(())
            }
        }
        let path =
            std::path::PathBuf::from(std::env::var_os("DVDP4_CC_ISO").expect("set DVDP4_CC_ISO"));
        let mut nav = Navigator::open(&path).unwrap();
        nav.start().unwrap();
        let route = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap().unwrap();
        let mut capture = Capture {
            decoder: dvd_p4_cea608::Decoder::default(),
            frames: 0,
            first: None,
            b_pictures: 0,
        };
        dvd_decode::decode_route(&path, &route, &mut capture).unwrap();
        assert_eq!(capture.frames, 180);
        assert!(capture.b_pictures > 0);
    }
}
