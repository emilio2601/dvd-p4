//! Shared DVD caption extraction.
pub(crate) use dvd_p4_playback::captions::Extractor;

#[cfg(test)]
mod tests {
    use crate::{
        dvd_decode::{self, Observer},
        dvd_navigation::Navigator,
    };
    use dvd_p4_host::HostDecodedFrame;
    use dvd_p4_player_core::VideoTimestamp;
    use std::io;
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
