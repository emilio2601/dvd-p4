//! MPEG-1 Layer II frame assembly for DVD MPEG audio PES packets.
//! See `docs/AUDIO_FORMATS.md` and `docs/DVD_NAVIGATION.md`.
use dvd_p4_mp2::{FrameHeader, HEADER_LEN, MAX_FRAME_LEN, SAMPLES_PER_FRAME};
use std::io;

fn invalid(message: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{message:?}"))
}

/// Time of the first PCM sample in one complete MP2 frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Mp2FrameStart {
    pub first_sample: u64,
    pub first_tick_720khz: u64,
}

/// Joins MP2 frames across PES payloads and tracks the 48 kHz sample clock.
pub struct Mp2PacketStream<B = [u8; MAX_FRAME_LEN]> {
    encoded: B,
    filled: usize,
    required: usize,
    synced: bool,
    seen: bool,
    channels: u8,
    pending_pts: Option<u64>,
    frame_pts: Option<u64>,
    anchor: Option<u64>,
    sample: u64,
}

impl Mp2PacketStream {
    /// Select a mono or stereo MPEG-1 Layer II stream.
    /// # Errors
    /// Rejects an invalid channel count.
    pub fn new(channels: u8) -> io::Result<Self> {
        Self::with_storage(channels, [0; MAX_FRAME_LEN])
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> Mp2PacketStream<B> {
    /// Uses caller-owned encoded-frame storage.
    /// # Errors
    /// Rejects an invalid channel count or short storage.
    pub fn with_storage(channels: u8, encoded: B) -> io::Result<Self> {
        if !(1..=2).contains(&channels) || encoded.as_ref().len() < MAX_FRAME_LEN {
            return Err(invalid("MP2 stream storage or channels"));
        }
        Ok(Self {
            encoded,
            filled: 0,
            required: HEADER_LEN,
            synced: false,
            seen: false,
            channels,
            pending_pts: None,
            frame_pts: None,
            anchor: None,
            sample: 0,
        })
    }

    /// Clears frame, timing, and seek state.
    pub fn reset(&mut self) {
        self.filled = 0;
        self.required = HEADER_LEN;
        self.synced = false;
        self.seen = false;
        self.pending_pts = None;
        self.frame_pts = None;
        self.anchor = None;
        self.sample = 0;
    }

    /// Sends complete frames to the decoder. Frames before the first PTS have no start time.
    /// # Errors
    /// Rejects an invalid selected frame, timestamp discontinuity, or callback failure.
    pub fn push_packet(
        &mut self,
        mut payload: &[u8],
        pts_90khz: Option<u64>,
        mut emit: impl FnMut(&[u8], Option<Mp2FrameStart>) -> io::Result<()>,
    ) -> io::Result<()> {
        if pts_90khz.is_some_and(|pts| pts >= 1 << 33) {
            return Err(invalid("MP2 PTS exceeds 33 bits"));
        }
        if let Some(pts) = pts_90khz
            && self.pending_pts.replace(pts).is_some()
        {
            return Err(invalid("MP2 PTS without frame start"));
        }
        while !payload.is_empty() {
            if self.filled == 0 {
                self.frame_pts = self.pending_pts.take();
            }
            let count = (self.required - self.filled).min(payload.len());
            self.encoded.as_mut()[self.filled..self.filled + count]
                .copy_from_slice(&payload[..count]);
            self.filled += count;
            payload = &payload[count..];
            if self.filled != self.required {
                break;
            }
            if self.required == HEADER_LEN {
                let header = FrameHeader::parse(&self.encoded.as_ref()[..HEADER_LEN]);
                let header = match header {
                    Ok(header) => header,
                    Err(error) if !self.synced => {
                        self.encoded.as_mut().copy_within(1..HEADER_LEN, 0);
                        self.filled = HEADER_LEN - 1;
                        self.frame_pts = self.pending_pts.take().or(self.frame_pts);
                        let _ = error;
                        continue;
                    }
                    Err(error) => return Err(invalid(error)),
                };
                if header.sample_rate_hz != 48_000
                    || header.mode.channels() != usize::from(self.channels)
                {
                    return Err(invalid("MP2 frame disagrees with DVD IFO"));
                }
                self.synced = true;
                self.required = header.frame_len;
                if self.required > HEADER_LEN {
                    continue;
                }
            }
            let start = self.frame_start()?;
            emit(&self.encoded.as_ref()[..self.required], start)?;
            self.seen = true;
            if start.is_some() {
                self.sample = self
                    .sample
                    .checked_add(SAMPLES_PER_FRAME as u64)
                    .ok_or_else(|| invalid("MP2 sample overflow"))?;
            }
            self.filled = 0;
            self.required = HEADER_LEN;
        }
        Ok(())
    }

    fn frame_start(&mut self) -> io::Result<Option<Mp2FrameStart>> {
        let Some(anchor) = self.anchor.or_else(|| self.frame_pts.map(|pts| pts * 8)) else {
            return Ok(None);
        };
        let tick = anchor
            .checked_add(
                self.sample
                    .checked_mul(15)
                    .ok_or_else(|| invalid("MP2 time overflow"))?,
            )
            .ok_or_else(|| invalid("MP2 time overflow"))?;
        if let Some(pts) = self.frame_pts {
            let modulus = 1_u64 << 33;
            let delta = pts.wrapping_sub((tick / 8) % modulus) & (modulus - 1);
            if delta > 1 && delta < modulus - 1 {
                return Err(invalid("MP2 timestamp discontinuity"));
            }
        }
        self.anchor = Some(anchor);
        Ok(Some(Mp2FrameStart {
            first_sample: self.sample,
            first_tick_720khz: tick,
        }))
    }

    /// Rejects a missing stream or incomplete final frame unless the route was cut.
    /// # Errors
    /// Reports a missing selected stream or incomplete final frame.
    pub fn finish(&self, cut_selection: bool) -> io::Result<usize> {
        if !self.seen {
            return Err(invalid("no selected MP2 frame"));
        }
        if self.anchor.is_none() {
            return Err(invalid("MP2 has no initial PTS"));
        }
        if self.filled != 0 && !cut_selection {
            return Err(invalid("incomplete final MP2 frame"));
        }
        Ok(self.filled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_pes_assigns_pts_to_the_next_frame_start() {
        let input = include_bytes!("../../../testdata/mp2/stereo48.mp2");
        let frame_len = FrameHeader::parse(input).unwrap().frame_len;
        let mut packets = Mp2PacketStream::new(2).unwrap();
        let mut starts = Vec::new();
        packets
            .push_packet(&input[..11], Some(90_000), |_, start| {
                starts.push(start);
                Ok(())
            })
            .unwrap();
        packets
            .push_packet(&input[11..frame_len + 4], Some(92_160), |_, start| {
                starts.push(start);
                Ok(())
            })
            .unwrap();
        packets
            .push_packet(&input[frame_len + 4..frame_len * 2], None, |_, start| {
                starts.push(start);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            starts,
            [
                Some(Mp2FrameStart {
                    first_sample: 0,
                    first_tick_720khz: 720_000,
                }),
                Some(Mp2FrameStart {
                    first_sample: 1152,
                    first_tick_720khz: 737_280,
                }),
            ]
        );
        assert_eq!(packets.finish(true).unwrap(), 0);
    }

    #[test]
    fn initial_unanchored_frame_is_decoded_but_not_presented() {
        let input = include_bytes!("../../../testdata/mp2/mono48.mp2");
        let frame_len = FrameHeader::parse(input).unwrap().frame_len;
        let mut packets = Mp2PacketStream::new(1).unwrap();
        let mut starts = Vec::new();
        packets
            .push_packet(&input[..frame_len], None, |_, start| {
                starts.push(start);
                Ok(())
            })
            .unwrap();
        packets
            .push_packet(
                &input[frame_len..frame_len * 2],
                Some(90_000),
                |_, start| {
                    starts.push(start);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(starts[0], None);
        assert_eq!(starts[1].unwrap().first_sample, 0);
        assert_eq!(starts[1].unwrap().first_tick_720khz, 720_000);
        assert!(packets.finish(true).is_ok());
    }

    #[test]
    fn rejects_missing_pts_wrong_format_and_incomplete_tail() {
        let mono = include_bytes!("../../../testdata/mp2/mono48.mp2");
        let frame_len = FrameHeader::parse(mono).unwrap().frame_len;
        let mut packets = Mp2PacketStream::new(1).unwrap();
        packets
            .push_packet(&mono[..frame_len], None, |_, start| {
                assert_eq!(start, None);
                Ok(())
            })
            .unwrap();
        assert!(packets.finish(false).is_err());
        packets.reset();
        packets
            .push_packet(&mono[..=frame_len], Some(90_000), |_, _| Ok(()))
            .unwrap();
        assert!(packets.finish(false).is_err());
        assert_eq!(packets.finish(true).unwrap(), 1);

        let stereo = include_bytes!("../../../testdata/mp2/stereo48.mp2");
        assert!(
            Mp2PacketStream::new(1)
                .unwrap()
                .push_packet(stereo, Some(90_000), |_, _| Ok(()))
                .is_err()
        );
        let wrong_rate = include_bytes!("../../../testdata/mp2/stereo44.mp2");
        assert!(
            Mp2PacketStream::new(2)
                .unwrap()
                .push_packet(wrong_rate, Some(90_000), |_, _| Ok(()))
                .is_err()
        );
    }
}
