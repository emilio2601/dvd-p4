#![no_std]
#![doc = "Bounded incremental MPEG-2 Program Stream and PES parsing."]

#[cfg(test)]
extern crate std;

const START_PREFIX: [u8; 3] = [0, 0, 1];
const PACK_START: u8 = 0xba;
const SYSTEM_HEADER: u8 = 0xbb;
const PROGRAM_STREAM_MAP: u8 = 0xbc;
const PRIVATE_STREAM_1: u8 = 0xbd;
const PADDING_STREAM: u8 = 0xbe;
const PRIVATE_STREAM_2: u8 = 0xbf;
const PROGRAM_END: u8 = 0xb9;
const PROGRAM_STREAM_DIRECTORY: u8 = 0xff;

/// Largest complete length-delimited unit including its six-byte prefix.
pub const MAX_UNIT_BYTES: usize = 65_541;

/// One parsed Program Stream unit borrowing the parser's scratch storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event<'a> {
    /// MPEG-2 pack header and its 27 MHz system clock reference.
    Pack { scr_27mhz: u64 },
    /// One MPEG-2 video PES payload.
    Video {
        stream_id: u8,
        pts_90khz: Option<u64>,
        dts_90khz: Option<u64>,
        payload: &'a [u8],
    },
    /// One MPEG audio PES payload, selected by its stream ID.
    Audio {
        stream_id: u8,
        pts_90khz: Option<u64>,
        payload: &'a [u8],
    },
    /// One DVD-private PES payload; DVD substream parsing is a later boundary.
    PrivateStream1 {
        pts_90khz: Option<u64>,
        dts_90khz: Option<u64>,
        payload: &'a [u8],
    },
    /// A recognized length-delimited unit intentionally ignored by the MVP.
    Skipped { stream_id: u8, bytes: usize },
    /// Program end code.
    End,
}

/// Fatal syntax or bounded-storage error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseError {
    /// Unit does not begin with `00 00 01`.
    StartCodePrefix,
    /// Start-code value is not valid at the Program Stream packet layer.
    UnexpectedStartCode(u8),
    /// Caller storage cannot contain the declared unit.
    ScratchTooSmall { required: usize, available: usize },
    /// A bounded length or offset overflowed.
    LengthOverflow,
    /// MPEG-2 pack marker, reserved, or stuffing bits were invalid.
    InvalidPack,
    /// PES marker or flag bits were invalid.
    InvalidPes,
    /// PES optional-header length did not contain its declared fields.
    InvalidPesHeaderLength,
    /// PTS or DTS marker bits/prefix were invalid.
    InvalidTimestamp,
    /// This constrained profile cannot delimit a zero-length PES packet.
    ZeroLengthPes,
    /// End of input arrived in the middle of a unit.
    Truncated,
    /// Parser was called again after a fatal error.
    Faulted,
}

/// Status after consuming a prefix of one input chunk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status<'a> {
    /// More bytes are required.
    NeedInput,
    /// One complete unit is available until the parser is called again.
    Event(Event<'a>),
    /// Fatal parser error.
    Error(ParseError),
}

/// Input prefix consumed and resulting parser status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Progress<'a> {
    /// Bytes consumed from the supplied chunk.
    pub consumed: usize,
    /// Parser state after consuming them.
    pub status: Status<'a>,
}

/// A PTS attached to one MPEG-2 picture start in elementary-stream coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PictureTimestamp {
    /// Absolute byte offset of the picture start-code prefix in the concatenated
    /// video elementary stream.
    pub picture_start: u64,
    /// Raw 33-bit PES presentation timestamp.
    pub pts_90khz: u64,
}

/// Failure while associating PES timestamps with MPEG-2 picture starts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimestampAssociationError {
    /// A second timestamp arrived before the prior one reached an access-unit
    /// start.
    TimestampWithoutPicture,
    /// The concatenated elementary-stream byte position overflowed.
    OffsetOverflow,
}

/// Bounded association of video PES PTS values with coded picture identities.
///
/// H.222.0 associates a PES timestamp with the first video access unit that
/// begins in that PES packet. An access unit begins at its sequence header
/// (`00 00 01 B3`) or GOP header (`00 00 01 B8`) when present, otherwise at
/// its picture start (`00 00 01 00`). This scanner binds each timestamp to the
/// access unit it opens and records it against the absolute elementary-stream
/// byte offset of that unit's picture start. A decoder can later take the
/// timestamp by its source range, even when B-picture reordering changes
/// output order.
///
/// The table is bounded. When it is full, the entry with the lowest picture
/// offset is discarded: that picture was never emitted by the decoder, and
/// its frame will fall back to inferred timing rather than aborting playback.
#[derive(Clone)]
pub struct VideoPtsAssociator<const CAPACITY: usize> {
    elementary_offset: u64,
    start_code_window: u32,
    window_bytes: u8,
    pending_pts: Option<u64>,
    pending_packet_start: u64,
    opened_pts: Option<u64>,
    entries: [Option<PictureTimestamp>; CAPACITY],
}

impl<const CAPACITY: usize> Default for VideoPtsAssociator<CAPACITY> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const CAPACITY: usize> VideoPtsAssociator<CAPACITY> {
    /// Creates an empty association table at elementary-stream byte zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            elementary_offset: 0,
            start_code_window: 0,
            window_bytes: 0,
            pending_pts: None,
            pending_packet_start: 0,
            opened_pts: None,
            entries: [None; CAPACITY],
        }
    }

    /// Scans one complete video PES payload in elementary-stream order.
    ///
    /// `pts_90khz` is the packet's raw 33-bit PTS. Payloads from other stream
    /// IDs must not be supplied because they do not advance this elementary
    /// stream's byte coordinates.
    ///
    /// # Errors
    ///
    /// Returns an error for ambiguous consecutive timestamps or an
    /// elementary-stream position overflow.
    pub fn push_packet(
        &mut self,
        pts_90khz: Option<u64>,
        payload: &[u8],
    ) -> Result<(), TimestampAssociationError> {
        self.begin_packet(pts_90khz)?;

        // The first three bytes can complete a window from an earlier PES.
        let mut window = self.start_code_window;
        let mut window_bytes = self.window_bytes;
        for (index, &byte) in payload[..payload.len().min(3)].iter().enumerate() {
            window = (window << 8) | u32::from(byte);
            window_bytes = window_bytes.saturating_add(1).min(4);
            if window_bytes == 4 {
                self.observe_window(window, index)?;
            }
        }

        let mut index = 3;
        while index < payload.len() {
            match payload[index - 1] {
                0x01 => {
                    if payload[index - 3] == 0 && payload[index - 2] == 0 {
                        self.observe_window(0x0000_0100 | u32::from(payload[index]), index)?;
                    }
                    index += 1;
                }
                0x00 => index += 1,
                _ => index += 3,
            }
        }
        self.end_packet(payload)
    }

    /// Starts one video PES when another scanner supplies its start codes.
    /// The caller must pass every code through [`Self::observe_start_code`]
    /// before it calls [`Self::end_packet`].
    ///
    /// # Errors
    ///
    /// Returns an error if an earlier timestamp still awaits a picture.
    pub fn begin_packet(
        &mut self,
        pts_90khz: Option<u64>,
    ) -> Result<(), TimestampAssociationError> {
        if let Some(pts) = pts_90khz {
            if self.pending_pts.is_some() {
                return Err(TimestampAssociationError::TimestampWithoutPicture);
            }
            self.pending_pts = Some(pts);
            self.pending_packet_start = self.elementary_offset;
        }
        Ok(())
    }

    /// Associates a code at its elementary-stream prefix offset.
    pub fn observe_start_code(&mut self, prefix_offset: u64, code: u8) {
        match code {
            0xb3 | 0xb8 => {
                if self.opened_pts.is_none() {
                    self.opened_pts = self.take_pending(prefix_offset);
                }
            }
            0x00 => {
                if let Some(pts_90khz) = self
                    .opened_pts
                    .take()
                    .or_else(|| self.take_pending(prefix_offset))
                {
                    self.record(PictureTimestamp {
                        picture_start: prefix_offset,
                        pts_90khz,
                    });
                }
            }
            _ => {}
        }
    }

    fn take_pending(&mut self, prefix_offset: u64) -> Option<u64> {
        // H.222.0 (10/2014), 2.4.3.7: the first byte owns the picture
        // start code. A prefix completed here can belong to an earlier PES.
        if prefix_offset < self.pending_packet_start {
            return None;
        }
        self.pending_pts.take()
    }

    /// Finishes the packet and retains its trailing bytes for a later
    /// standalone [`Self::push_packet`] call.
    ///
    /// # Errors
    ///
    /// Returns an error if the elementary stream offset overflows.
    pub fn end_packet(&mut self, payload: &[u8]) -> Result<(), TimestampAssociationError> {
        if let Some(tail) = payload.last_chunk::<4>() {
            self.start_code_window = u32::from_be_bytes(*tail);
            self.window_bytes = 4;
        } else {
            for &byte in payload {
                self.start_code_window = (self.start_code_window << 8) | u32::from(byte);
                self.window_bytes = self.window_bytes.saturating_add(1).min(4);
            }
        }
        self.elementary_offset = self
            .elementary_offset
            .checked_add(
                u64::try_from(payload.len())
                    .map_err(|_| TimestampAssociationError::OffsetOverflow)?,
            )
            .ok_or(TimestampAssociationError::OffsetOverflow)?;
        Ok(())
    }

    /// Applies the access-unit rules to the four-byte window whose last byte
    /// sits at `index` within the current packet.
    fn observe_window(
        &mut self,
        window: u32,
        index: usize,
    ) -> Result<(), TimestampAssociationError> {
        if window & 0xffff_ff00 == 0x0000_0100 {
            let code = window.to_be_bytes()[3];
            if matches!(code, 0x00 | 0xb3 | 0xb8) {
                let prefix_offset = self
                    .elementary_offset
                    .checked_add(
                        u64::try_from(index)
                            .map_err(|_| TimestampAssociationError::OffsetOverflow)?,
                    )
                    .and_then(|end| end.checked_sub(3))
                    .ok_or(TimestampAssociationError::OffsetOverflow)?;
                self.observe_start_code(prefix_offset, code);
            }
        }
        Ok(())
    }

    fn record(&mut self, timestamp: PictureTimestamp) {
        let slot = self.entries.iter_mut().min_by_key(|entry| {
            entry.map_or(0, |existing| existing.picture_start.saturating_add(1))
        });
        if let Some(slot) = slot {
            *slot = Some(timestamp);
        }
    }

    /// Removes the PTS associated with an exact decoder picture-start offset.
    ///
    /// The decoder may call this in presentation order; lookup is by source
    /// identity and is therefore independent of output reordering.
    #[must_use]
    pub fn take(&mut self, picture_start: u64) -> Option<u64> {
        self.entries
            .iter_mut()
            .find(|entry| {
                entry
                    .as_ref()
                    .is_some_and(|timestamp| timestamp.picture_start == picture_start)
            })
            .and_then(Option::take)
            .map(|timestamp| timestamp.pts_90khz)
    }

    /// Absolute size of the video elementary stream scanned so far.
    #[must_use]
    pub const fn elementary_offset(&self) -> u64 {
        self.elementary_offset
    }
}

/// Incremental parser using caller-owned, bounded complete-unit storage.
pub struct ProgramStreamParser<'a> {
    scratch: &'a mut [u8],
    used: usize,
    required: Option<usize>,
    faulted: bool,
}

impl<'a> ProgramStreamParser<'a> {
    /// Creates a parser. A full-profile caller should supply
    /// [`MAX_UNIT_BYTES`] bytes.
    #[must_use]
    pub fn new(scratch: &'a mut [u8]) -> Self {
        Self {
            scratch,
            used: 0,
            required: None,
            faulted: false,
        }
    }

    /// Consumes bytes up to one complete Program Stream event.
    /// Discards buffered input and clears a fault so parsing can resume on a
    /// pack boundary, as after a skipped read.
    pub fn reset(&mut self) {
        self.used = 0;
        self.required = None;
        self.faulted = false;
    }

    pub fn push<'parser>(&'parser mut self, input: &[u8]) -> Progress<'parser> {
        if self.faulted {
            return Progress {
                consumed: 0,
                status: Status::Error(ParseError::Faulted),
            };
        }

        let mut consumed = 0_usize;
        loop {
            if let Some(required) = self.required {
                let take = (required - self.used).min(input.len() - consumed);
                self.scratch[self.used..self.used + take]
                    .copy_from_slice(&input[consumed..consumed + take]);
                self.used += take;
                consumed += take;
                if self.used == required {
                    let parsed = match parse_complete(&self.scratch[..required]) {
                        Ok(parsed) => parsed,
                        Err(error) => return self.fail(consumed, error),
                    };
                    self.used = 0;
                    self.required = None;
                    let event = parsed.borrow(&self.scratch[..required]);
                    return Progress {
                        consumed,
                        status: Status::Event(event),
                    };
                }
            } else {
                let header_needed = if self.used < 4 {
                    4
                } else {
                    minimum_header(self.scratch[3])
                };
                if header_needed > self.scratch.len() {
                    return self.fail(
                        consumed,
                        ParseError::ScratchTooSmall {
                            required: header_needed,
                            available: self.scratch.len(),
                        },
                    );
                }
                let take = (header_needed - self.used).min(input.len() - consumed);
                self.scratch[self.used..self.used + take]
                    .copy_from_slice(&input[consumed..consumed + take]);
                self.used += take;
                consumed += take;
                if self.used < header_needed {
                    return Progress {
                        consumed,
                        status: Status::NeedInput,
                    };
                }
                if self.scratch[..3] != START_PREFIX {
                    return self.fail(consumed, ParseError::StartCodePrefix);
                }
                let full_header = minimum_header(self.scratch[3]);
                if full_header > self.scratch.len() {
                    return self.fail(
                        consumed,
                        ParseError::ScratchTooSmall {
                            required: full_header,
                            available: self.scratch.len(),
                        },
                    );
                }
                if self.used < full_header {
                    if consumed == input.len() {
                        return Progress {
                            consumed,
                            status: Status::NeedInput,
                        };
                    }
                    continue;
                }
                let required = match declared_unit_length(&self.scratch[..header_needed]) {
                    Ok(required) => required,
                    Err(error) => return self.fail(consumed, error),
                };
                if required > self.scratch.len() {
                    return self.fail(
                        consumed,
                        ParseError::ScratchTooSmall {
                            required,
                            available: self.scratch.len(),
                        },
                    );
                }
                self.required = Some(required);
                continue;
            }

            if consumed == input.len() {
                return Progress {
                    consumed,
                    status: Status::NeedInput,
                };
            }
        }
    }

    /// Validates that input ended between units.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError::Truncated`] for a partial unit or the prior fatal
    /// error state when faulted.
    pub const fn finish(&self) -> Result<(), ParseError> {
        if self.faulted {
            Err(ParseError::Faulted)
        } else if self.used == 0 {
            Ok(())
        } else {
            Err(ParseError::Truncated)
        }
    }

    fn fail(&mut self, consumed: usize, error: ParseError) -> Progress<'_> {
        self.faulted = true;
        Progress {
            consumed,
            status: Status::Error(error),
        }
    }
}

fn minimum_header(code: u8) -> usize {
    if code == PROGRAM_END {
        4
    } else if code == PACK_START {
        14
    } else {
        6
    }
}

fn declared_unit_length(bytes: &[u8]) -> Result<usize, ParseError> {
    let code = bytes[3];
    match code {
        PROGRAM_END => Ok(4),
        PACK_START => 14_usize
            .checked_add(usize::from(bytes[13] & 0x07))
            .ok_or(ParseError::LengthOverflow),
        SYSTEM_HEADER
        | PROGRAM_STREAM_MAP
        | PRIVATE_STREAM_1
        | PADDING_STREAM
        | PRIVATE_STREAM_2
        | 0xc0..=0xef
        | 0xf0..=PROGRAM_STREAM_DIRECTORY => {
            let payload = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
            if payload == 0 && is_pes_with_optional_header(code) {
                return Err(ParseError::ZeroLengthPes);
            }
            6_usize
                .checked_add(payload)
                .ok_or(ParseError::LengthOverflow)
        }
        code => Err(ParseError::UnexpectedStartCode(code)),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ParsedEvent {
    Pack {
        scr_27mhz: u64,
    },
    Video {
        stream_id: u8,
        pts_90khz: Option<u64>,
        dts_90khz: Option<u64>,
        payload_offset: usize,
    },
    Audio {
        stream_id: u8,
        pts_90khz: Option<u64>,
        payload_offset: usize,
    },
    PrivateStream1 {
        pts_90khz: Option<u64>,
        dts_90khz: Option<u64>,
        payload_offset: usize,
    },
    Skipped {
        stream_id: u8,
        bytes: usize,
    },
    End,
}

impl ParsedEvent {
    fn borrow(self, bytes: &[u8]) -> Event<'_> {
        match self {
            Self::Pack { scr_27mhz } => Event::Pack { scr_27mhz },
            Self::Video {
                stream_id,
                pts_90khz,
                dts_90khz,
                payload_offset,
            } => Event::Video {
                stream_id,
                pts_90khz,
                dts_90khz,
                payload: &bytes[payload_offset..],
            },
            Self::PrivateStream1 {
                pts_90khz,
                dts_90khz,
                payload_offset,
            } => Event::PrivateStream1 {
                pts_90khz,
                dts_90khz,
                payload: &bytes[payload_offset..],
            },
            Self::Audio {
                stream_id,
                pts_90khz,
                payload_offset,
            } => Event::Audio {
                stream_id,
                pts_90khz,
                payload: &bytes[payload_offset..],
            },
            Self::Skipped { stream_id, bytes } => Event::Skipped { stream_id, bytes },
            Self::End => Event::End,
        }
    }
}

fn parse_complete(bytes: &[u8]) -> Result<ParsedEvent, ParseError> {
    match bytes[3] {
        PROGRAM_END => Ok(ParsedEvent::End),
        PACK_START => parse_pack(bytes),
        code if is_pes_with_optional_header(code) => parse_pes(bytes, code),
        stream_id => Ok(ParsedEvent::Skipped {
            stream_id,
            bytes: bytes.len(),
        }),
    }
}

fn parse_pack(bytes: &[u8]) -> Result<ParsedEvent, ParseError> {
    if bytes.len() < 14
        || bytes[4] & 0xc4 != 0x44
        || bytes[6] & 0x04 == 0
        || bytes[8] & 0x04 == 0
        || bytes[9] & 0x01 == 0
        || bytes[12] & 0x03 != 0x03
        || bytes[13] & 0xf8 != 0xf8
        || bytes[14..].iter().any(|&byte| byte != 0xff)
    {
        return Err(ParseError::InvalidPack);
    }
    let base = (u64::from((bytes[4] >> 3) & 0x07) << 30)
        | (u64::from(bytes[4] & 0x03) << 28)
        | (u64::from(bytes[5]) << 20)
        | (u64::from((bytes[6] >> 3) & 0x1f) << 15)
        | (u64::from(bytes[6] & 0x03) << 13)
        | (u64::from(bytes[7]) << 5)
        | u64::from(bytes[8] >> 3);
    let extension = (u64::from(bytes[8] & 0x03) << 7) | u64::from(bytes[9] >> 1);
    Ok(ParsedEvent::Pack {
        scr_27mhz: base * 300 + extension,
    })
}

fn is_pes_with_optional_header(stream_id: u8) -> bool {
    !matches!(
        stream_id,
        PROGRAM_STREAM_MAP
            | PADDING_STREAM
            | PRIVATE_STREAM_2
            | 0xf0
            | 0xf1
            | 0xf2
            | 0xf8
            | PROGRAM_STREAM_DIRECTORY
    ) && matches!(stream_id, PRIVATE_STREAM_1 | 0xc0..=0xef | 0xf3..=0xfe)
}

fn parse_pes(bytes: &[u8], stream_id: u8) -> Result<ParsedEvent, ParseError> {
    if bytes.len() < 9 || bytes[6] & 0xc0 != 0x80 {
        return Err(ParseError::InvalidPes);
    }
    let pts_dts_flags = bytes[7] >> 6;
    if pts_dts_flags == 1 {
        return Err(ParseError::InvalidPes);
    }
    let header_len = usize::from(bytes[8]);
    let payload_offset = 9_usize
        .checked_add(header_len)
        .ok_or(ParseError::LengthOverflow)?;
    if payload_offset > bytes.len() {
        return Err(ParseError::InvalidPesHeaderLength);
    }
    let (pts, dts) = match pts_dts_flags {
        0 => (None, None),
        2 => {
            if header_len < 5 {
                return Err(ParseError::InvalidPesHeaderLength);
            }
            (Some(parse_timestamp(&bytes[9..14], 0x2)?), None)
        }
        3 => {
            if header_len < 10 {
                return Err(ParseError::InvalidPesHeaderLength);
            }
            (
                Some(parse_timestamp(&bytes[9..14], 0x3)?),
                Some(parse_timestamp(&bytes[14..19], 0x1)?),
            )
        }
        _ => return Err(ParseError::InvalidPes),
    };
    match stream_id {
        0xe0..=0xef => Ok(ParsedEvent::Video {
            stream_id,
            pts_90khz: pts,
            dts_90khz: dts,
            payload_offset,
        }),
        0xc0..=0xdf => Ok(ParsedEvent::Audio {
            stream_id,
            pts_90khz: pts,
            payload_offset,
        }),
        PRIVATE_STREAM_1 => Ok(ParsedEvent::PrivateStream1 {
            pts_90khz: pts,
            dts_90khz: dts,
            payload_offset,
        }),
        _ => Ok(ParsedEvent::Skipped {
            stream_id,
            bytes: bytes.len(),
        }),
    }
}

fn parse_timestamp(bytes: &[u8], prefix: u8) -> Result<u64, ParseError> {
    if bytes.len() != 5
        || bytes[0] >> 4 != prefix
        || bytes[0] & 1 == 0
        || bytes[2] & 1 == 0
        || bytes[4] & 1 == 0
    {
        return Err(ParseError::InvalidTimestamp);
    }
    Ok((u64::from((bytes[0] >> 1) & 0x07) << 30)
        | (u64::from(bytes[1]) << 22)
        | (u64::from(bytes[2] >> 1) << 15)
        | (u64::from(bytes[3]) << 7)
        | u64::from(bytes[4] >> 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO_PES: [u8; 17] = [
        0x00, 0x00, 0x01, 0xe0, 0x00, 0x0b, 0x80, 0x80, 0x05, 0x21, 0x00, 0x05, 0xbf, 0x21, 0xaa,
        0xbb, 0xcc,
    ];

    #[test]
    fn video_pts_and_payload_survive_every_input_split() {
        for split in 0..=VIDEO_PES.len() {
            let mut scratch = [0; 32];
            let mut parser = ProgramStreamParser::new(&mut scratch);
            let first = parser.push(&VIDEO_PES[..split]);
            assert_eq!(first.consumed, split);
            match first.status {
                Status::Event(event) => {
                    assert_eq!(split, VIDEO_PES.len());
                    assert_video(event);
                }
                Status::NeedInput => {
                    let second = parser.push(&VIDEO_PES[split..]);
                    assert_eq!(second.consumed, VIDEO_PES.len() - split);
                    let Status::Event(event) = second.status else {
                        panic!("expected event, got {:?}", second.status);
                    };
                    assert_video(event);
                }
                Status::Error(error) => panic!("unexpected error: {error:?}"),
            }
            assert_eq!(parser.finish(), Ok(()));
        }
    }

    #[test]
    fn pack_header_decodes_scr_and_checks_stuffing() {
        let pack = [
            0, 0, 1, 0xba, 0x44, 0, 0x04, 0, 0x04, 1, 1, 0, 3, 0xfa, 0xff, 0xff,
        ];
        let mut scratch = [0; 16];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        assert_eq!(
            parser.push(&pack),
            Progress {
                consumed: pack.len(),
                status: Status::Event(Event::Pack { scr_27mhz: 0 }),
            }
        );

        let mut bad = pack;
        bad[15] = 0;
        let mut scratch = [0; 16];
        assert_eq!(
            ProgramStreamParser::new(&mut scratch).push(&bad).status,
            Status::Error(ParseError::InvalidPack)
        );
    }

    #[test]
    fn private_stream_and_skips_are_length_delimited() {
        let private = [0, 0, 1, 0xbd, 0, 7, 0x80, 0, 0, 0xa0, 1, 2, 3];
        let mut scratch = [0; 16];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        assert_eq!(
            parser.push(&private).status,
            Status::Event(Event::PrivateStream1 {
                pts_90khz: None,
                dts_90khz: None,
                payload: &[0xa0, 1, 2, 3],
            })
        );

        let padding = [0, 0, 1, 0xbe, 0, 2, 0xff, 0xff];
        assert_eq!(
            parser.push(&padding).status,
            Status::Event(Event::Skipped {
                stream_id: PADDING_STREAM,
                bytes: padding.len(),
            })
        );
    }

    #[test]
    fn mpeg_audio_pes_exposes_selected_stream_and_payload() {
        let packet = [0, 0, 1, 0xc3, 0, 7, 0x80, 0, 0, 1, 2, 3, 4];
        for split in 0..=packet.len() {
            let mut scratch = [0; 16];
            let mut parser = ProgramStreamParser::new(&mut scratch);
            let first = parser.push(&packet[..split]);
            let event = match first.status {
                Status::Event(event) => event,
                Status::NeedInput => {
                    let next = parser.push(&packet[split..]);
                    let Status::Event(event) = next.status else {
                        panic!("expected MPEG audio PES");
                    };
                    event
                }
                Status::Error(error) => panic!("unexpected PES error: {error:?}"),
            };
            assert_eq!(
                event,
                Event::Audio {
                    stream_id: 0xc3,
                    pts_90khz: None,
                    payload: &[1, 2, 3, 4],
                }
            );
        }
    }

    #[test]
    fn rejects_invalid_markers_zero_length_and_small_scratch() {
        let mut bad_timestamp = VIDEO_PES;
        bad_timestamp[13] = 0x20;
        let mut scratch = [0; 32];
        assert_eq!(
            ProgramStreamParser::new(&mut scratch)
                .push(&bad_timestamp)
                .status,
            Status::Error(ParseError::InvalidTimestamp)
        );

        let zero_length = [0, 0, 1, 0xe0, 0, 0];
        let mut scratch = [0; 32];
        assert_eq!(
            ProgramStreamParser::new(&mut scratch)
                .push(&zero_length)
                .status,
            Status::Error(ParseError::ZeroLengthPes)
        );

        let mut tiny = [0; 8];
        let tiny_len = tiny.len();
        assert_eq!(
            ProgramStreamParser::new(&mut tiny).push(&VIDEO_PES).status,
            Status::Error(ParseError::ScratchTooSmall {
                required: VIDEO_PES.len(),
                available: tiny_len,
            })
        );
    }

    #[test]
    fn reports_truncation_and_faulting() {
        let mut scratch = [0; 32];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        assert_eq!(parser.push(&VIDEO_PES[..10]).status, Status::NeedInput);
        assert_eq!(parser.finish(), Err(ParseError::Truncated));

        let mut scratch = [0; 8];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        assert_eq!(
            parser.push(&[1, 2, 3, 4]).status,
            Status::Error(ParseError::StartCodePrefix)
        );
        assert_eq!(parser.push(&[]).status, Status::Error(ParseError::Faulted));
    }

    #[test]
    fn reset_clears_a_fault_and_buffered_input() {
        let mut scratch = [0; 8];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        assert_eq!(
            parser.push(&[1, 2, 3, 4]).status,
            Status::Error(ParseError::StartCodePrefix)
        );
        parser.reset();
        assert_eq!(parser.push(&[]).status, Status::NeedInput);

        let mut scratch = [0; 64];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        assert_eq!(parser.push(&VIDEO_PES[..10]).status, Status::NeedInput);
        parser.reset();
        assert!(matches!(
            parser.push(&VIDEO_PES).status,
            Status::Event(Event::Video { .. })
        ));
    }

    #[test]
    fn associates_pts_across_packet_boundaries_by_picture_source_offset() {
        let mut timestamps = VideoPtsAssociator::<4>::new();
        timestamps
            .push_packet(Some(90_000), &[0xaa, 0x00, 0x00])
            .unwrap();
        timestamps
            .push_packet(None, &[0x01, 0x00, 0x12, 0x34, 0x00, 0x00, 0x01, 0x00])
            .unwrap();
        timestamps
            .push_packet(Some(96_006), &[0x00, 0x00, 0x01, 0x00, 0x55])
            .unwrap();

        assert_eq!(timestamps.elementary_offset(), 16);
        assert_eq!(timestamps.take(8), None);
        assert_eq!(timestamps.take(1), Some(90_000));
        assert_eq!(timestamps.take(11), Some(96_006));
        assert_eq!(timestamps.take(1), None);
    }

    #[test]
    fn a_split_picture_prefix_does_not_take_the_next_packets_pts() {
        for split in 1..=3 {
            // Literal picture bytes: the first prefix starts in the old PES;
            // only the second picture starts in the timestamped PES.
            let pictures = [0, 0, 1, 0, 0x11, 0, 0, 1, 0, 0x22];
            let mut timestamps = VideoPtsAssociator::<4>::new();
            timestamps.push_packet(None, &pictures[..split]).unwrap();
            timestamps
                .push_packet(Some(93_003), &pictures[split..])
                .unwrap();
            assert_eq!(timestamps.take(0), None, "split={split}");
            assert_eq!(timestamps.take(5), Some(93_003), "split={split}");

            // The externally supplied scanner uses the same packet ownership.
            let mut supplied = VideoPtsAssociator::<4>::new();
            supplied.begin_packet(None).unwrap();
            supplied.end_packet(&pictures[..split]).unwrap();
            supplied.begin_packet(Some(93_003)).unwrap();
            supplied.observe_start_code(0, 0);
            supplied.observe_start_code(5, 0);
            supplied.end_packet(&pictures[split..]).unwrap();
            assert_eq!(supplied.take(0), None);
            assert_eq!(supplied.take(5), Some(93_003));
        }
    }

    #[test]
    fn reordered_lookup_does_not_reassign_timestamps() {
        let mut timestamps = VideoPtsAssociator::<3>::new();
        timestamps
            .push_packet(Some(9_000), &[0, 0, 1, 0, 0x11])
            .unwrap();
        timestamps
            .push_packet(Some(18_000), &[0, 0, 1, 0, 0x22])
            .unwrap();
        timestamps
            .push_packet(Some(12_000), &[0, 0, 1, 0, 0x33])
            .unwrap();

        assert_eq!(timestamps.take(10), Some(12_000));
        assert_eq!(timestamps.take(0), Some(9_000));
        assert_eq!(timestamps.take(5), Some(18_000));
    }

    #[test]
    fn binds_pts_to_the_access_unit_opened_by_a_sequence_or_gop_header() {
        let mut timestamps = VideoPtsAssociator::<4>::new();
        timestamps
            .push_packet(Some(100), &[0x00, 0x00, 0x01, 0xb3, 0x11])
            .unwrap();
        timestamps
            .push_packet(
                Some(200),
                &[
                    0x00, 0x00, 0x01, 0x00, 0x22, 0x00, 0x00, 0x01, 0xb8, 0x00, 0x00, 0x01, 0x00,
                ],
            )
            .unwrap();

        assert_eq!(timestamps.take(5), Some(100));
        assert_eq!(timestamps.take(14), Some(200));
    }

    #[test]
    fn reports_ambiguous_timestamps_and_evicts_the_oldest_unclaimed_picture() {
        let mut ambiguous = VideoPtsAssociator::<1>::new();
        ambiguous.push_packet(Some(1), &[0xaa]).unwrap();
        assert_eq!(
            ambiguous.push_packet(Some(2), &[0xbb]),
            Err(TimestampAssociationError::TimestampWithoutPicture)
        );

        let mut full = VideoPtsAssociator::<2>::new();
        full.push_packet(Some(1), &[0, 0, 1, 0]).unwrap();
        full.push_packet(Some(2), &[0, 0, 1, 0]).unwrap();
        full.push_packet(Some(3), &[0, 0, 1, 0]).unwrap();
        assert_eq!(full.take(0), None);
        assert_eq!(full.take(4), Some(2));
        assert_eq!(full.take(8), Some(3));
    }

    /// Byte-serial reference for the prefix-skipping scanner.
    struct SerialAssociator {
        offset: u64,
        window: u32,
        window_bytes: u8,
        pending: Option<u64>,
        pending_from: u64,
        opened: Option<u64>,
        found: [(u64, u64); 64],
        count: usize,
    }

    impl SerialAssociator {
        fn push(&mut self, pts: Option<u64>, payload: &[u8]) {
            if let Some(pts) = pts {
                self.pending = Some(pts);
                self.pending_from = self.offset;
            }
            for (index, &byte) in payload.iter().enumerate() {
                self.window = (self.window << 8) | u32::from(byte);
                self.window_bytes = self.window_bytes.saturating_add(1).min(4);
                if self.window_bytes < 4 {
                    continue;
                }
                let belongs = self.offset + index as u64 >= self.pending_from + 3;
                match self.window {
                    0x0000_01b3 | 0x0000_01b8 => {
                        if self.opened.is_none() && belongs {
                            self.opened = self.pending.take();
                        }
                    }
                    0x0000_0100 => {
                        if let Some(pts) = self
                            .opened
                            .take()
                            .or_else(|| if belongs { self.pending.take() } else { None })
                        {
                            self.found[self.count] = (self.offset + index as u64 - 3, pts);
                            self.count += 1;
                        }
                    }
                    _ => {}
                }
            }
            self.offset += payload.len() as u64;
        }
    }

    #[test]
    fn prefix_skipping_scan_matches_the_byte_serial_reference() {
        // Sparse alphabet so start-code prefixes, lone zeros, and ones are
        // frequent, with packet splits landing inside prefixes.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut stream = [0_u8; 4_096];
        for byte in &mut stream {
            *byte = match next() % 16 {
                0..=5 => 0x00,
                6..=8 => 0x01,
                9 => 0xb3,
                10 => 0xb8,
                _ => u8::try_from(next() % 256).unwrap_or(0xff),
            };
        }
        let mut reference = SerialAssociator {
            offset: 0,
            window: 0,
            window_bytes: 0,
            pending: None,
            pending_from: 0,
            opened: None,
            found: [(0, 0); 64],
            count: 0,
        };
        let mut scanner = VideoPtsAssociator::<64>::new();
        let mut cursor = 0;
        let mut packet = 0_u64;
        while cursor < stream.len() {
            let len = usize::try_from(1 + next() % 23).unwrap_or(1);
            let end = (cursor + len).min(stream.len());
            let pts =
                (packet.is_multiple_of(3) && reference.pending.is_none()).then_some(packet * 3_003);
            let payload = &stream[cursor..end];
            reference.push(pts, payload);
            scanner
                .push_packet(pts, payload)
                .expect("a scanner PTS may never wait for more than one picture here");
            // Drain both after each packet so a full table never evicts.
            for (picture_start, pts) in &reference.found[..reference.count] {
                assert_eq!(scanner.take(*picture_start), Some(*pts));
            }
            reference.count = 0;
            cursor = end;
            packet += 1;
        }
        assert_eq!(scanner.elementary_offset(), stream.len() as u64);
        assert_eq!(scanner.take(0), None);
    }

    fn assert_video(event: Event<'_>) {
        assert_eq!(
            event,
            Event::Video {
                stream_id: 0xe0,
                pts_90khz: Some(90_000),
                dts_90khz: None,
                payload: &[0xaa, 0xbb, 0xcc],
            }
        );
    }
}
