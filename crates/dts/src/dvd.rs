//! DVD DTS packet reassembly with bounded caller-owned coded-frame storage.
use crate::{
    DvdPacketError, DvdPacketHeader, Error, Frame, FrameHeader, HEADER_LEN, MAX_FRAME_LEN,
};

/// Error while assembling a selected DVD DTS substream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketError<E> {
    Header(DvdPacketError),
    Core(Error),
    InvalidStreamNumber,
    StorageTooShort { actual: usize },
    PointerDisagreement,
    FrameCountDisagreement { declared: u8, observed: u8 },
    IncompleteFinalFrame { bytes: usize },
    Sink(E),
}

/// Join DTS Core frames across DVD PES payloads in caller-owned storage.
pub struct DvdFrameAssembler<B = [u8; MAX_FRAME_LEN]> {
    selected_stream: u8,
    encoded: B,
    filled: usize,
    required: usize,
    current_header: Option<FrameHeader>,
    current_pts_90khz: Option<u64>,
    synced: bool,
}

impl DvdFrameAssembler<[u8; MAX_FRAME_LEN]> {
    /// Select physical DVD DTS stream number `0..=7`.
    ///
    /// # Errors
    /// Validates the DVD stream number in `0..=7`.
    pub const fn new(stream_number: u8) -> Result<Self, PacketError<()>> {
        if stream_number > 7 {
            return Err(PacketError::InvalidStreamNumber);
        }
        Ok(Self {
            selected_stream: stream_number,
            encoded: [0; MAX_FRAME_LEN],
            filled: 0,
            required: HEADER_LEN,
            current_header: None,
            current_pts_90khz: None,
            synced: false,
        })
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> DvdFrameAssembler<B> {
    /// Use platform-owned frame storage, at least 16,384 bytes long.
    ///
    /// # Errors
    /// Validates the DVD stream number and the 16,384-byte storage size.
    pub fn with_storage(stream_number: u8, encoded: B) -> Result<Self, PacketError<()>> {
        if stream_number > 7 {
            return Err(PacketError::InvalidStreamNumber);
        }
        if encoded.as_ref().len() < MAX_FRAME_LEN {
            return Err(PacketError::StorageTooShort {
                actual: encoded.as_ref().len(),
            });
        }
        Ok(Self {
            selected_stream: stream_number,
            encoded,
            filled: 0,
            required: HEADER_LEN,
            current_header: None,
            current_pts_90khz: None,
            synced: false,
        })
    }

    /// Number of encoded bytes retained from a partial Core frame.
    #[must_use]
    pub const fn pending_bytes(&self) -> usize {
        self.filled
    }

    /// Start at the next frame boundary. A seek must also reset its PTS anchor.
    pub fn reset(&mut self) {
        self.filled = 0;
        self.required = HEADER_LEN;
        self.current_header = None;
        self.current_pts_90khz = None;
        self.synced = false;
    }

    /// Reassemble one complete DVD `private_stream_1` PES payload.
    ///
    /// An unselected substream is ignored. On the first selected packet, input
    /// before its first frame start is discarded. Each complete Core frame is
    /// emitted in stream order. The PES PTS is attached to its first frame
    /// start, even when that frame ends in a later packet. A callback failure
    /// leaves the selection unusable until `reset`.
    ///
    /// # Errors
    /// Checks packet fields, Core headers, and DVD frame pointer agreement.
    /// Reports callback errors through `PacketError::Sink`.
    pub fn push_packet<E>(
        &mut self,
        payload: &[u8],
        pts_90khz: Option<u64>,
        mut emit: impl FnMut(Frame<'_>, Option<u64>) -> Result<(), E>,
    ) -> Result<(), PacketError<E>> {
        let Some(&id) = payload.first() else {
            return Err(PacketError::Header(DvdPacketError::Truncated { actual: 0 }));
        };
        if id != 0x88 + self.selected_stream {
            return Ok(());
        }
        let packet = DvdPacketHeader::parse(payload).map_err(PacketError::Header)?;
        let first = packet.first_frame_offset;
        let mut cursor = 4;
        if !self.synced {
            let Some(offset) = first else {
                return Ok(());
            };
            cursor = offset;
            self.synced = true;
        }
        let mut starts = 0_u8;
        while cursor < payload.len() {
            if self.filled == 0 {
                if starts == 0 && first != Some(cursor) {
                    return Err(PacketError::PointerDisagreement);
                }
                starts = starts.saturating_add(1);
                self.required = HEADER_LEN;
                self.current_header = None;
                self.current_pts_90khz = if first == Some(cursor) {
                    pts_90khz
                } else {
                    None
                };
            }
            let copy = (self.required - self.filled).min(payload.len() - cursor);
            self.encoded.as_mut()[self.filled..self.filled + copy]
                .copy_from_slice(&payload[cursor..cursor + copy]);
            self.filled += copy;
            cursor += copy;
            if self.filled < self.required {
                break;
            }
            if self.current_header.is_none() {
                let header = FrameHeader::parse(&self.encoded.as_ref()[..HEADER_LEN])
                    .map_err(PacketError::Core)?;
                self.required = header.frame_len;
                self.current_header = Some(header);
                if self.filled < self.required {
                    continue;
                }
            }
            let header = FrameHeader::parse(&self.encoded.as_ref()[..HEADER_LEN])
                .map_err(PacketError::Core)?;
            emit(
                Frame {
                    header,
                    bytes: &self.encoded.as_ref()[..self.required],
                },
                self.current_pts_90khz,
            )
            .map_err(PacketError::Sink)?;
            self.filled = 0;
            self.current_header = None;
            self.current_pts_90khz = None;
        }
        if starts != packet.frame_starts {
            return Err(PacketError::FrameCountDisagreement {
                declared: packet.frame_starts,
                observed: starts,
            });
        }
        Ok(())
    }

    /// Check that the selected stream ended on a Core frame boundary.
    ///
    /// # Errors
    /// Reports a trailing partial frame. A selected chapter cut can discard it.
    pub const fn finish(&self) -> Result<(), PacketError<()>> {
        if self.filled == 0 {
            Ok(())
        } else {
            Err(PacketError::IncompleteFinalFrame { bytes: self.filled })
        }
    }
}
