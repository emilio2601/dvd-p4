//! Byte-level framing for the version-1 M0 drive-RPC profile.

use crate::{Cdb, DataDirection, MAX_CDB_LEN, MAX_SENSE_LEN, MmcCompletion, MmcRequest, SenseData};

/// Fixed frame header length.
pub const HEADER_LEN: usize = 16;
/// Maximum payload accepted by one frame.
pub const MAX_FRAME_PAYLOAD: u32 = 16 * 1_024;
/// Maximum data phase accepted by one MMC request.
pub const MAX_MMC_TRANSFER: u32 = 128 * 1_024;
/// Bytes of data carried after an [`MMC_DATA_PREFIX_LEN`] prefix.
pub const MAX_MMC_DATA_BYTES: usize = MAX_FRAME_PAYLOAD as usize - MMC_DATA_PREFIX_LEN;
/// Fixed prefix of an MMC data chunk.
pub const MMC_DATA_PREFIX_LEN: usize = 4;
/// Encoded MMC request payload length.
pub const MMC_REQUEST_LEN: usize = 28;
/// Fixed portion of an MMC completion payload, before sense bytes.
pub const MMC_COMPLETION_PREFIX_LEN: usize = 16;
/// Fixed HELLO and CAPABILITIES payload length.
pub const SESSION_LIMITS_LEN: usize = 8;
/// Fixed prefix of an ERROR payload, before optional UTF-8 diagnostics.
pub const ERROR_PREFIX_LEN: usize = 4;

const MAGIC: [u8; 4] = *b"D4AV";
const VERSION: u8 = 1;

/// Final chunk of a logical message or transfer.
pub const FLAG_END: u16 = 1;

/// Resource limits advertised during the M0 session handshake.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionLimits {
    /// Largest frame payload accepted by the endpoint.
    pub max_frame_payload: u32,
    /// Largest data phase accepted for one MMC request.
    pub max_mmc_transfer: u32,
}

impl SessionLimits {
    /// Limits required by the frozen M0 profile.
    pub const M0: Self = Self {
        max_frame_payload: MAX_FRAME_PAYLOAD,
        max_mmc_transfer: MAX_MMC_TRANSFER,
    };

    /// Encodes a HELLO or CAPABILITIES payload.
    #[must_use]
    pub fn encode(self) -> [u8; SESSION_LIMITS_LEN] {
        let mut bytes = [0; SESSION_LIMITS_LEN];
        bytes[..4].copy_from_slice(&self.max_frame_payload.to_le_bytes());
        bytes[4..].copy_from_slice(&self.max_mmc_transfer.to_le_bytes());
        bytes
    }

    /// Decodes a HELLO or CAPABILITIES payload.
    ///
    /// # Errors
    ///
    /// Returns an error unless the payload has the fixed eight-byte layout.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        if bytes.len() != SESSION_LIMITS_LEN {
            return Err(WireError::InvalidPayloadLength {
                expected: SESSION_LIMITS_LEN,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            max_frame_payload: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            max_mmc_transfer: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        })
    }
}

/// Stable ERROR codes used by the M0 session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum ErrorCode {
    /// A frame or payload was malformed.
    Malformed = 1,
    /// A valid message arrived in the wrong session state.
    InvalidState = 2,
    /// The peer cannot meet a mandatory profile limit.
    UnsupportedCapability = 3,
    /// A local device or operating-system operation failed.
    LocalIo = 4,
    /// A bounded operation exceeded its deadline.
    Timeout = 5,
}

impl TryFrom<u16> for ErrorCode {
    type Error = u16;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Malformed),
            2 => Ok(Self::InvalidState),
            3 => Ok(Self::UnsupportedCapability),
            4 => Ok(Self::LocalIo),
            5 => Ok(Self::Timeout),
            value => Err(value),
        }
    }
}

/// Message kind in the M0 profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum FrameKind {
    /// Initiator session greeting.
    Hello = 0x01,
    /// Proxy capability response.
    Capabilities = 0x02,
    /// MMC command request.
    MmcRequest = 0x10,
    /// One offset-addressed MMC data chunk.
    MmcData = 0x11,
    /// Final raw MMC completion.
    MmcComplete = 0x12,
    /// Structured session error.
    Error = 0x7f,
}

impl TryFrom<u8> for FrameKind {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, u8> {
        match value {
            0x01 => Ok(Self::Hello),
            0x02 => Ok(Self::Capabilities),
            0x10 => Ok(Self::MmcRequest),
            0x11 => Ok(Self::MmcData),
            0x12 => Ok(Self::MmcComplete),
            0x7f => Ok(Self::Error),
            value => Err(value),
        }
    }
}

/// Decoded fixed frame header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    /// Message kind.
    pub kind: FrameKind,
    /// Kind-specific flags.
    pub flags: u16,
    /// Nonzero request identifier, or zero for session messages.
    pub id: u32,
    /// Following payload length.
    pub payload_len: u32,
}

impl FrameHeader {
    /// Encodes the fixed little-endian header.
    #[must_use]
    pub fn encode(self) -> [u8; HEADER_LEN] {
        let mut bytes = [0; HEADER_LEN];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4] = VERSION;
        bytes[5] = self.kind as u8;
        bytes[6..8].copy_from_slice(&self.flags.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.id.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.payload_len.to_le_bytes());
        bytes
    }

    /// Decodes and validates one fixed header.
    ///
    /// # Errors
    ///
    /// Returns a typed framing error for invalid magic, version, kind, flags,
    /// identifier, or payload length.
    pub fn decode(bytes: &[u8; HEADER_LEN]) -> Result<Self, WireError> {
        if bytes[..4] != MAGIC {
            return Err(WireError::BadMagic);
        }
        if bytes[4] != VERSION {
            return Err(WireError::UnsupportedVersion(bytes[4]));
        }
        let kind = FrameKind::try_from(bytes[5]).map_err(WireError::UnknownKind)?;
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        if flags & !FLAG_END != 0 {
            return Err(WireError::ReservedFlags(flags));
        }
        let id = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        match kind {
            FrameKind::Hello | FrameKind::Capabilities if id != 0 => {
                return Err(WireError::InvalidIdentifier { kind, id });
            }
            FrameKind::MmcRequest | FrameKind::MmcData | FrameKind::MmcComplete if id == 0 => {
                return Err(WireError::InvalidIdentifier { kind, id });
            }
            _ => {}
        }
        let payload_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        if payload_len > MAX_FRAME_PAYLOAD {
            return Err(WireError::PayloadTooLarge(payload_len));
        }
        Ok(Self {
            kind,
            flags,
            id,
            payload_len,
        })
    }
}

/// Fully assembled borrowed frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame<'a> {
    /// Validated header.
    pub header: FrameHeader,
    /// Payload bytes.
    pub payload: &'a [u8],
}

/// Framing or payload validation error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WireError {
    /// Header magic did not match `D4AV`.
    BadMagic,
    /// Header requested an unsupported protocol version.
    UnsupportedVersion(u8),
    /// Message kind is not assigned in this profile.
    UnknownKind(u8),
    /// A reserved header flag was set.
    ReservedFlags(u16),
    /// Session/request identifier does not match the message class.
    InvalidIdentifier {
        /// Decoded kind.
        kind: FrameKind,
        /// Invalid identifier.
        id: u32,
    },
    /// Declared payload exceeds the protocol limit.
    PayloadTooLarge(u32),
    /// Caller-provided frame scratch is too small.
    ScratchTooSmall {
        /// Required bytes.
        required: usize,
        /// Available bytes.
        available: usize,
    },
    /// Parser was used after an error without a session reset.
    Poisoned,
    /// Payload length does not match its message kind.
    InvalidPayloadLength {
        /// Expected length when fixed, or minimum length otherwise.
        expected: usize,
        /// Actual length.
        actual: usize,
    },
    /// Reserved payload byte or field was nonzero.
    ReservedPayload,
    /// MMC CDB length was invalid.
    InvalidCdbLength(u8),
    /// MMC data direction was invalid.
    InvalidDirection(u8),
    /// MMC request exceeds the bounded transfer limit.
    MmcTransferTooLarge(u32),
    /// MMC completion sense length disagrees with the payload.
    InvalidSenseLength(u8),
    /// M0 supports only logical unit zero.
    InvalidLun(u8),
    /// A command timeout of zero is not permitted on the wire.
    InvalidTimeout,
    /// ERROR payload contains an unknown code.
    UnknownErrorCode(u16),
}

/// Result of consuming one arbitrary input chunk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeProgress<'a> {
    /// Prefix consumed from the provided input.
    pub consumed: usize,
    /// Parser status after consuming that prefix.
    pub status: DecodeStatus<'a>,
}

/// Incremental parser status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeStatus<'a> {
    /// More bytes are needed.
    NeedInput,
    /// One complete frame is available until the decoder is called again.
    Frame(Frame<'a>),
    /// Fatal session framing error.
    Error(WireError),
}

/// Incremental decoder that makes CDC packet boundaries irrelevant.
pub struct FrameDecoder<'a> {
    scratch: &'a mut [u8],
    header_bytes: [u8; HEADER_LEN],
    header_used: usize,
    payload_used: usize,
    pending: Option<FrameHeader>,
    poisoned: bool,
}

impl<'a> FrameDecoder<'a> {
    /// Creates a decoder using caller-owned bounded payload storage.
    #[must_use]
    pub fn new(scratch: &'a mut [u8]) -> Self {
        Self {
            scratch,
            header_bytes: [0; HEADER_LEN],
            header_used: 0,
            payload_used: 0,
            pending: None,
            poisoned: false,
        }
    }

    /// Consumes bytes up to one frame, retaining partial headers and payloads.
    pub fn push<'decoder>(&'decoder mut self, input: &[u8]) -> DecodeProgress<'decoder> {
        if self.poisoned {
            return DecodeProgress {
                consumed: 0,
                status: DecodeStatus::Error(WireError::Poisoned),
            };
        }

        let mut consumed = 0;
        if self.pending.is_none() {
            let take = (HEADER_LEN - self.header_used).min(input.len());
            self.header_bytes[self.header_used..self.header_used + take]
                .copy_from_slice(&input[..take]);
            self.header_used += take;
            consumed += take;
            if self.header_used != HEADER_LEN {
                return DecodeProgress {
                    consumed,
                    status: DecodeStatus::NeedInput,
                };
            }
            let header = match FrameHeader::decode(&self.header_bytes) {
                Ok(header) => header,
                Err(error) => return self.fail(consumed, error),
            };
            let required = match u16::try_from(header.payload_len) {
                Ok(length) => usize::from(length),
                Err(_) => {
                    return self.fail(consumed, WireError::PayloadTooLarge(header.payload_len));
                }
            };
            if required > self.scratch.len() {
                return self.fail(
                    consumed,
                    WireError::ScratchTooSmall {
                        required,
                        available: self.scratch.len(),
                    },
                );
            }
            self.pending = Some(header);
        }

        let Some(header) = self.pending else {
            return self.fail(consumed, WireError::Poisoned);
        };
        let payload_len = match u16::try_from(header.payload_len) {
            Ok(length) => usize::from(length),
            Err(_) => return self.fail(consumed, WireError::PayloadTooLarge(header.payload_len)),
        };
        let take = (payload_len - self.payload_used).min(input.len() - consumed);
        self.scratch[self.payload_used..self.payload_used + take]
            .copy_from_slice(&input[consumed..consumed + take]);
        self.payload_used += take;
        consumed += take;
        if self.payload_used != payload_len {
            return DecodeProgress {
                consumed,
                status: DecodeStatus::NeedInput,
            };
        }

        self.header_used = 0;
        self.payload_used = 0;
        self.pending = None;
        DecodeProgress {
            consumed,
            status: DecodeStatus::Frame(Frame {
                header,
                payload: &self.scratch[..payload_len],
            }),
        }
    }

    fn fail(&mut self, consumed: usize, error: WireError) -> DecodeProgress<'_> {
        self.poisoned = true;
        DecodeProgress {
            consumed,
            status: DecodeStatus::Error(error),
        }
    }
}

/// MMC request plus the target logical unit carried on the wire.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WireMmcRequest {
    /// Target LUN, zero for the MVP.
    pub lun: u8,
    /// Portable command request.
    pub request: MmcRequest,
}

impl WireMmcRequest {
    /// Encodes the fixed request payload.
    #[must_use]
    pub fn encode(self) -> [u8; MMC_REQUEST_LEN] {
        let mut bytes = [0; MMC_REQUEST_LEN];
        bytes[0] = self.lun;
        bytes[1] = self.request.cdb.len();
        bytes[2] = self.request.direction as u8;
        bytes[4..8].copy_from_slice(&self.request.transfer_len.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.request.timeout_ms.to_le_bytes());
        let cdb = self.request.cdb.as_bytes();
        bytes[12..12 + cdb.len()].copy_from_slice(cdb);
        bytes
    }

    /// Decodes and validates the fixed request payload.
    ///
    /// # Errors
    ///
    /// Returns a typed payload error for invalid length, reserved fields, CDB,
    /// direction, transfer limit, or nonzero CDB padding.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        if bytes.len() != MMC_REQUEST_LEN {
            return Err(WireError::InvalidPayloadLength {
                expected: MMC_REQUEST_LEN,
                actual: bytes.len(),
            });
        }
        if bytes[3] != 0 {
            return Err(WireError::ReservedPayload);
        }
        if bytes[0] != 0 {
            return Err(WireError::InvalidLun(bytes[0]));
        }
        let cdb_len = bytes[1];
        if cdb_len == 0 || usize::from(cdb_len) > MAX_CDB_LEN {
            return Err(WireError::InvalidCdbLength(cdb_len));
        }
        if bytes[12 + usize::from(cdb_len)..]
            .iter()
            .any(|&byte| byte != 0)
        {
            return Err(WireError::ReservedPayload);
        }
        let direction = DataDirection::try_from(bytes[2]).map_err(WireError::InvalidDirection)?;
        let transfer_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if transfer_len > MAX_MMC_TRANSFER {
            return Err(WireError::MmcTransferTooLarge(transfer_len));
        }
        if (direction == DataDirection::None) != (transfer_len == 0) {
            return Err(WireError::InvalidDirection(bytes[2]));
        }
        let timeout_ms = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if timeout_ms == 0 {
            return Err(WireError::InvalidTimeout);
        }
        let cdb = Cdb::new(&bytes[12..12 + usize::from(cdb_len)])
            .map_err(|_| WireError::InvalidCdbLength(cdb_len))?;
        Ok(Self {
            lun: bytes[0],
            request: MmcRequest::new(cdb, direction, transfer_len, timeout_ms),
        })
    }
}

/// Borrowed offset-addressed data carried by one `MMC_DATA` frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WireMmcData<'a> {
    /// Byte offset within the request data phase.
    pub offset: u32,
    /// Bytes beginning at `offset`.
    pub data: &'a [u8],
}

/// Encodes an `MMC_DATA` payload into caller-provided storage.
///
/// # Errors
///
/// Returns the required size when `dst` is too short or the chunk exceeds one
/// frame's data capacity.
pub fn encode_data(offset: u32, data: &[u8], dst: &mut [u8]) -> Result<usize, usize> {
    let required = MMC_DATA_PREFIX_LEN.saturating_add(data.len());
    if data.len() > MAX_MMC_DATA_BYTES || dst.len() < required {
        return Err(required);
    }
    dst[..4].copy_from_slice(&offset.to_le_bytes());
    dst[4..required].copy_from_slice(data);
    Ok(required)
}

/// Decodes one `MMC_DATA` payload.
///
/// # Errors
///
/// Returns an error when the required offset prefix is absent.
pub fn decode_data(bytes: &[u8]) -> Result<WireMmcData<'_>, WireError> {
    if bytes.len() < MMC_DATA_PREFIX_LEN {
        return Err(WireError::InvalidPayloadLength {
            expected: MMC_DATA_PREFIX_LEN,
            actual: bytes.len(),
        });
    }
    Ok(WireMmcData {
        offset: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        data: &bytes[4..],
    })
}

/// Encodes an ERROR payload with optional UTF-8 diagnostic bytes.
///
/// # Errors
///
/// Returns the required size when `dst` is too short or the diagnostic would
/// exceed a frame payload.
pub fn encode_error(code: ErrorCode, diagnostic: &str, dst: &mut [u8]) -> Result<usize, usize> {
    let required = ERROR_PREFIX_LEN.saturating_add(diagnostic.len());
    if required > MAX_FRAME_PAYLOAD as usize || dst.len() < required {
        return Err(required);
    }
    dst[..required].fill(0);
    dst[..2].copy_from_slice(&(code as u16).to_le_bytes());
    dst[4..required].copy_from_slice(diagnostic.as_bytes());
    Ok(required)
}

/// Decodes an ERROR payload and returns its stable code and diagnostic bytes.
///
/// The caller may validate the optional diagnostic as UTF-8 for display.
///
/// # Errors
///
/// Returns an error for a short payload, nonzero reserved field, or unknown
/// error code.
pub fn decode_error(bytes: &[u8]) -> Result<(ErrorCode, &[u8]), WireError> {
    if bytes.len() < ERROR_PREFIX_LEN {
        return Err(WireError::InvalidPayloadLength {
            expected: ERROR_PREFIX_LEN,
            actual: bytes.len(),
        });
    }
    if bytes[2..4] != [0, 0] {
        return Err(WireError::ReservedPayload);
    }
    let raw_code = u16::from_le_bytes([bytes[0], bytes[1]]);
    let code = ErrorCode::try_from(raw_code).map_err(WireError::UnknownErrorCode)?;
    Ok((code, &bytes[4..]))
}

/// Encodes a completion into caller-provided payload storage.
///
/// # Errors
///
/// Returns the required size when `dst` is too short.
pub fn encode_completion(completion: &MmcCompletion, dst: &mut [u8]) -> Result<usize, usize> {
    let sense = completion.sense.as_bytes();
    let required = MMC_COMPLETION_PREFIX_LEN + sense.len();
    if dst.len() < required {
        return Err(required);
    }
    dst[..required].fill(0);
    dst[0] = completion.scsi_status;
    dst[1] = completion.sense.len();
    dst[2..4].copy_from_slice(&completion.host_status.to_le_bytes());
    dst[4..6].copy_from_slice(&completion.driver_status.to_le_bytes());
    dst[8..12].copy_from_slice(&completion.residual.to_le_bytes());
    dst[12..16].copy_from_slice(&completion.duration_ms.to_le_bytes());
    dst[16..required].copy_from_slice(sense);
    Ok(required)
}

/// Decodes one completion payload.
///
/// # Errors
///
/// Returns a typed payload error for an invalid prefix, reserved field, or
/// sense length.
pub fn decode_completion(bytes: &[u8]) -> Result<MmcCompletion, WireError> {
    if bytes.len() < MMC_COMPLETION_PREFIX_LEN {
        return Err(WireError::InvalidPayloadLength {
            expected: MMC_COMPLETION_PREFIX_LEN,
            actual: bytes.len(),
        });
    }
    if bytes[6..8] != [0, 0] {
        return Err(WireError::ReservedPayload);
    }
    let sense_len = bytes[1];
    if usize::from(sense_len) > MAX_SENSE_LEN
        || bytes.len() != MMC_COMPLETION_PREFIX_LEN + usize::from(sense_len)
    {
        return Err(WireError::InvalidSenseLength(sense_len));
    }
    let sense =
        SenseData::new(&bytes[16..]).map_err(|_| WireError::InvalidSenseLength(sense_len))?;
    Ok(MmcCompletion {
        scsi_status: bytes[0],
        host_status: u16::from_le_bytes([bytes[2], bytes[3]]),
        driver_status: u16::from_le_bytes([bytes[4], bytes[5]]),
        residual: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        duration_ms: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        sense,
    })
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::{
        DecodeStatus, ERROR_PREFIX_LEN, ErrorCode, FLAG_END, FrameDecoder, FrameHeader, FrameKind,
        HEADER_LEN, MMC_COMPLETION_PREFIX_LEN, SESSION_LIMITS_LEN, SessionLimits, WireError,
        WireMmcRequest, decode_completion, decode_data, decode_error, encode_completion,
        encode_data, encode_error,
    };
    use crate::{DataDirection, MmcCompletion, MmcRequest, SenseData, commands};

    #[test]
    fn header_has_stable_little_endian_layout() {
        let header = FrameHeader {
            kind: FrameKind::MmcData,
            flags: FLAG_END,
            id: 0x1234_5678,
            payload_len: 0x1020,
        };
        assert_eq!(
            header.encode(),
            [
                b'D', b'4', b'A', b'V', 1, 0x11, 1, 0, 0x78, 0x56, 0x34, 0x12, 0x20, 0x10, 0, 0,
            ]
        );
        assert_eq!(FrameHeader::decode(&header.encode()), Ok(header));
    }

    #[test]
    fn decoder_ignores_every_input_partition() {
        let header = FrameHeader {
            kind: FrameKind::MmcData,
            flags: FLAG_END,
            id: 7,
            payload_len: 5,
        };
        let mut encoded = Vec::from(header.encode());
        encoded.extend_from_slice(b"hello");

        for split in 0..=encoded.len() {
            let mut scratch = [0; 8];
            let mut decoder = FrameDecoder::new(&mut scratch);
            let first = decoder.push(&encoded[..split]);
            let mut offset = first.consumed;
            if let DecodeStatus::Frame(frame) = first.status {
                assert_eq!(frame.payload, b"hello");
                assert_eq!(offset, encoded.len());
                continue;
            }
            assert_eq!(first.status, DecodeStatus::NeedInput);
            while offset < encoded.len() {
                let progress = decoder.push(&encoded[offset..]);
                offset += progress.consumed;
                match progress.status {
                    DecodeStatus::NeedInput => {}
                    DecodeStatus::Frame(frame) => {
                        assert_eq!(frame.header, header);
                        assert_eq!(frame.payload, b"hello");
                        break;
                    }
                    DecodeStatus::Error(error) => panic!("unexpected error: {error:?}"),
                }
            }
            assert_eq!(offset, encoded.len());
        }
    }

    #[test]
    fn decoder_stops_at_one_frame_and_poisoning_requires_reset() {
        let header = FrameHeader {
            kind: FrameKind::MmcComplete,
            flags: 0,
            id: 1,
            payload_len: 0,
        };
        let mut input = Vec::from(header.encode());
        input.extend_from_slice(&header.encode());
        let mut scratch = [];
        let mut decoder = FrameDecoder::new(&mut scratch);
        let progress = decoder.push(&input);
        assert_eq!(progress.consumed, HEADER_LEN);
        assert!(matches!(progress.status, DecodeStatus::Frame(_)));

        let mut bad = header.encode();
        bad[0] = 0;
        let mut decoder = FrameDecoder::new(&mut scratch);
        assert_eq!(
            decoder.push(&bad).status,
            DecodeStatus::Error(WireError::BadMagic)
        );
        assert_eq!(
            decoder.push(&[]).status,
            DecodeStatus::Error(WireError::Poisoned)
        );
    }

    #[test]
    fn request_round_trips_and_rejects_padding() {
        let request = WireMmcRequest {
            lun: 0,
            request: MmcRequest::new(
                commands::read_12(12, 4),
                DataDirection::FromDrive,
                8_192,
                30_000,
            ),
        };
        let encoded = request.encode();
        assert_eq!(WireMmcRequest::decode(&encoded), Ok(request));

        let mut bad = encoded;
        bad[27] = 1;
        assert_eq!(
            WireMmcRequest::decode(&bad),
            Err(WireError::ReservedPayload)
        );
    }

    #[test]
    fn session_limits_have_stable_layout() {
        let literal = [0x00, 0x40, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00];
        assert_eq!(SessionLimits::decode(&literal), Ok(SessionLimits::M0));
        assert_eq!(SessionLimits::M0.encode(), literal);
        assert_eq!(
            SessionLimits::decode(&literal[..SESSION_LIMITS_LEN - 1]),
            Err(WireError::InvalidPayloadLength {
                expected: SESSION_LIMITS_LEN,
                actual: SESSION_LIMITS_LEN - 1,
            })
        );
    }

    #[test]
    fn data_chunk_uses_an_independent_offset_prefix() {
        let literal = [0x78, 0x56, 0x34, 0x12, 0xaa, 0xbb, 0xcc];
        let decoded = decode_data(&literal).unwrap();
        assert_eq!(decoded.offset, 0x1234_5678);
        assert_eq!(decoded.data, [0xaa, 0xbb, 0xcc]);

        let mut encoded = [0; 7];
        assert_eq!(
            encode_data(0x1234_5678, &[0xaa, 0xbb, 0xcc], &mut encoded),
            Ok(encoded.len())
        );
        assert_eq!(encoded, literal);
    }

    #[test]
    fn error_payload_has_stable_prefix_and_checks_reserved_bytes() {
        let literal = [4, 0, 0, 0, b'd', b'i', b's', b'k'];
        assert_eq!(
            decode_error(&literal),
            Ok((ErrorCode::LocalIo, &b"disk"[..]))
        );

        let mut encoded = [0; ERROR_PREFIX_LEN + 4];
        assert_eq!(
            encode_error(ErrorCode::LocalIo, "disk", &mut encoded),
            Ok(encoded.len())
        );
        assert_eq!(encoded, literal);

        let mut bad = literal;
        bad[2] = 1;
        assert_eq!(decode_error(&bad), Err(WireError::ReservedPayload));
    }

    #[test]
    fn completion_round_trips_with_raw_sense() {
        let completion = MmcCompletion {
            scsi_status: 2,
            host_status: 3,
            driver_status: 4,
            residual: 2_048,
            duration_ms: 99,
            sense: SenseData::new(&[0x70, 0, 6, 1, 2]).unwrap(),
        };
        let mut bytes = [0; MMC_COMPLETION_PREFIX_LEN + 5];
        assert_eq!(encode_completion(&completion, &mut bytes), Ok(bytes.len()));
        assert_eq!(decode_completion(&bytes), Ok(completion));
    }
}
