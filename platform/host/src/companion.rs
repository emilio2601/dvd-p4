//! Host side of the frozen M0 MMC proxy session.

use std::fmt;
use std::io::{self, Read, Write};

use dvd_p4_mmc::wire::{
    ErrorCode, FLAG_END, FrameHeader, FrameKind, HEADER_LEN, MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES,
    MAX_MMC_TRANSFER, MMC_COMPLETION_PREFIX_LEN, SessionLimits, WireError, WireMmcRequest,
    decode_data, decode_error, encode_completion, encode_data, encode_error,
};
use dvd_p4_mmc::{DataDirection, MAX_SENSE_LEN, MmcCompletion, MmcTransport};

/// Clean reason why an M0 service loop returned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionEnd {
    /// The peer closed the link between requests.
    PeerClosed,
}

/// Fatal M0 session failure.
#[derive(Debug)]
pub enum SessionError<E> {
    /// Reading or writing the P4 link failed.
    Io(io::Error),
    /// The peer sent invalid wire bytes.
    Wire(WireError),
    /// A well-formed frame violated session ordering or transfer invariants.
    Protocol(&'static str),
    /// The peer explicitly ended the session with an ERROR frame.
    Peer {
        /// Stable peer error code.
        code: ErrorCode,
        /// Lossy diagnostic supplied by the peer.
        diagnostic: String,
    },
    /// The local SCSI backend could not produce a trustworthy completion.
    Transport(E),
}

impl<E: fmt::Display> fmt::Display for SessionError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "P4 link I/O failed: {error}"),
            Self::Wire(error) => write!(formatter, "invalid P4 frame: {error:?}"),
            Self::Protocol(message) => write!(formatter, "P4 protocol violation: {message}"),
            Self::Peer { code, diagnostic } => {
                write!(formatter, "P4 ended the session ({code:?}): {diagnostic}")
            }
            Self::Transport(error) => write!(formatter, "SCSI backend failed: {error}"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for SessionError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Transport(error) => Some(error),
            Self::Wire(_) | Self::Protocol(_) | Self::Peer { .. } => None,
        }
    }
}

impl<E> From<io::Error> for SessionError<E> {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl<E> From<WireError> for SessionError<E> {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

struct IncomingFrame {
    header: FrameHeader,
    payload: Vec<u8>,
}

/// Serves one blocking M0 session over an ordered full-duplex byte stream.
///
/// The P4 initiates the session with HELLO. The host responds with
/// CAPABILITIES, then executes one MMC request at a time. This routine owns no
/// serial or SCSI platform details, which keeps the session usable with future
/// link and drive backends.
///
/// # Errors
///
/// Returns on malformed input, invalid session ordering, link failure, an
/// explicit peer ERROR, or a SCSI backend failure without a completion.
pub fn serve_m0<L, T>(link: &mut L, transport: &mut T) -> Result<SessionEnd, SessionError<T::Error>>
where
    L: Read + Write,
    T: MmcTransport,
{
    let hello = read_frame(link)?.ok_or(SessionError::Protocol("EOF before HELLO"))?;
    if hello.header.kind != FrameKind::Hello || hello.header.flags != 0 || hello.header.id != 0 {
        return fail_protocol(link, hello.header.id, "expected HELLO");
    }
    let peer_limits = SessionLimits::decode(&hello.payload)?;
    let completion_payload_len = u32::try_from(MMC_COMPLETION_PREFIX_LEN + MAX_SENSE_LEN)
        .map_err(|_| SessionError::Protocol("portable completion bound does not fit u32"))?;
    if peer_limits.max_frame_payload < MAX_FRAME_PAYLOAD
        || peer_limits.max_frame_payload < completion_payload_len
        || peer_limits.max_mmc_transfer < MAX_MMC_TRANSFER
    {
        send_error(
            link,
            0,
            ErrorCode::UnsupportedCapability,
            "peer limits do not support M0",
        )?;
        return Err(SessionError::Protocol("peer limits do not support M0"));
    }
    write_frame(
        link,
        FrameHeader {
            kind: FrameKind::Capabilities,
            flags: 0,
            id: 0,
            payload_len: 8,
        },
        &SessionLimits::M0.encode(),
    )?;

    loop {
        let Some(frame) = read_frame(link)? else {
            return Ok(SessionEnd::PeerClosed);
        };
        match frame.header.kind {
            FrameKind::MmcRequest => {
                if frame.header.flags != FLAG_END {
                    return fail_protocol(link, frame.header.id, "MMC_REQUEST must set END");
                }
                let wire_request = WireMmcRequest::decode(&frame.payload)?;
                serve_request(link, transport, frame.header.id, wire_request)?;
            }
            FrameKind::Error => {
                let (code, diagnostic) = decode_error(&frame.payload)?;
                return Err(SessionError::Peer {
                    code,
                    diagnostic: String::from_utf8_lossy(diagnostic).into_owned(),
                });
            }
            _ => {
                return fail_protocol(link, frame.header.id, "expected MMC_REQUEST");
            }
        }
    }
}

fn serve_request<L, T>(
    link: &mut L,
    transport: &mut T,
    id: u32,
    wire_request: WireMmcRequest,
) -> Result<(), SessionError<T::Error>>
where
    L: Read + Write,
    T: MmcTransport,
{
    let request = wire_request.request;
    let data_len = usize::try_from(request.transfer_len)
        .map_err(|_| SessionError::Protocol("transfer length does not fit host address space"))?;
    let mut data = vec![0; data_len];

    if request.direction == DataDirection::ToDrive {
        receive_data(link, id, &mut data)?;
    }

    let completion = match transport.execute(request, &mut data) {
        Ok(completion) => completion,
        Err(error) => {
            send_error(link, id, ErrorCode::LocalIo, "SCSI backend failure")?;
            return Err(SessionError::Transport(error));
        }
    };
    validate_completion(request.transfer_len, &completion)?;

    if request.direction == DataDirection::FromDrive {
        let valid_len = usize::try_from(request.transfer_len - completion.residual)
            .map_err(|_| SessionError::Protocol("valid transfer length does not fit host"))?;
        send_data(link, id, &data[..valid_len])?;
    }
    send_completion(link, id, &completion)
}

fn validate_completion<E>(
    transfer_len: u32,
    completion: &MmcCompletion,
) -> Result<(), SessionError<E>> {
    if completion.residual > transfer_len {
        return Err(SessionError::Protocol(
            "SCSI backend returned an oversized residual",
        ));
    }
    Ok(())
}

fn receive_data<L, E>(link: &mut L, id: u32, dst: &mut [u8]) -> Result<(), SessionError<E>>
where
    L: Read + Write,
{
    let mut offset = 0_usize;
    while offset < dst.len() {
        let frame = read_frame(link)?.ok_or(SessionError::Protocol("EOF during MMC_DATA"))?;
        if frame.header.kind != FrameKind::MmcData || frame.header.id != id {
            return fail_protocol(link, id, "expected MMC_DATA for live request");
        }
        let chunk = decode_data(&frame.payload)?;
        if usize::try_from(chunk.offset).ok() != Some(offset) {
            return fail_protocol(link, id, "MMC_DATA offset is not contiguous");
        }
        if chunk.data.is_empty() || chunk.data.len() > dst.len() - offset {
            return fail_protocol(link, id, "invalid MMC_DATA chunk length");
        }
        let next_offset = offset + chunk.data.len();
        let is_final = next_offset == dst.len();
        if (frame.header.flags == FLAG_END) != is_final {
            return fail_protocol(link, id, "MMC_DATA END does not mark final byte");
        }
        dst[offset..next_offset].copy_from_slice(chunk.data);
        offset = next_offset;
    }
    Ok(())
}

fn send_data<L, E>(link: &mut L, id: u32, data: &[u8]) -> Result<(), SessionError<E>>
where
    L: Write,
{
    for (index, chunk) in data.chunks(MAX_MMC_DATA_BYTES).enumerate() {
        let offset = index
            .checked_mul(MAX_MMC_DATA_BYTES)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(SessionError::Protocol("MMC_DATA offset overflow"))?;
        let mut payload = vec![0; chunk.len() + 4];
        let payload_len = encode_data(offset, chunk, &mut payload)
            .map_err(|_| SessionError::Protocol("MMC_DATA encoding buffer is too short"))?;
        let flags = if usize::try_from(offset)
            .ok()
            .and_then(|value| value.checked_add(chunk.len()))
            == Some(data.len())
        {
            FLAG_END
        } else {
            0
        };
        write_frame(
            link,
            FrameHeader {
                kind: FrameKind::MmcData,
                flags,
                id,
                payload_len: u32::try_from(payload_len)
                    .map_err(|_| SessionError::Protocol("MMC_DATA payload overflow"))?,
            },
            &payload[..payload_len],
        )?;
    }
    Ok(())
}

fn send_completion<L, E>(
    link: &mut L,
    id: u32,
    completion: &MmcCompletion,
) -> Result<(), SessionError<E>>
where
    L: Write,
{
    let mut payload = [0; MMC_COMPLETION_PREFIX_LEN + MAX_SENSE_LEN];
    let payload_len = encode_completion(completion, &mut payload)
        .map_err(|_| SessionError::Protocol("MMC_COMPLETE buffer is too short"))?;
    write_frame(
        link,
        FrameHeader {
            kind: FrameKind::MmcComplete,
            flags: FLAG_END,
            id,
            payload_len: u32::try_from(payload_len)
                .map_err(|_| SessionError::Protocol("MMC_COMPLETE payload overflow"))?,
        },
        &payload[..payload_len],
    )
}

fn read_frame<L, E>(link: &mut L) -> Result<Option<IncomingFrame>, SessionError<E>>
where
    L: Read,
{
    let mut header_bytes = [0; HEADER_LEN];
    if !read_exact_or_eof(link, &mut header_bytes)? {
        return Ok(None);
    }
    let header = FrameHeader::decode(&header_bytes)?;
    let payload_len = usize::try_from(header.payload_len)
        .map_err(|_| SessionError::Protocol("frame payload does not fit host"))?;
    let mut payload = vec![0; payload_len];
    read_exact_required(link, &mut payload)?;
    Ok(Some(IncomingFrame { header, payload }))
}

fn read_exact_or_eof(reader: &mut impl Read, dst: &mut [u8]) -> io::Result<bool> {
    let mut used = 0;
    while used < dst.len() {
        match reader.read(&mut dst[used..]) {
            Ok(0) if used == 0 => return Ok(false),
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(count) => used += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

fn read_exact_required(reader: &mut impl Read, dst: &mut [u8]) -> io::Result<()> {
    if read_exact_or_eof(reader, dst)? || dst.is_empty() {
        Ok(())
    } else {
        Err(io::Error::from(io::ErrorKind::UnexpectedEof))
    }
}

fn write_frame<L, E>(
    link: &mut L,
    header: FrameHeader,
    payload: &[u8],
) -> Result<(), SessionError<E>>
where
    L: Write,
{
    if usize::try_from(header.payload_len).ok() != Some(payload.len())
        || payload.len() > MAX_FRAME_PAYLOAD as usize
    {
        return Err(SessionError::Protocol("outgoing frame length mismatch"));
    }
    link.write_all(&header.encode())?;
    link.write_all(payload)?;
    link.flush()?;
    Ok(())
}

fn send_error<L, E>(
    link: &mut L,
    id: u32,
    code: ErrorCode,
    diagnostic: &str,
) -> Result<(), SessionError<E>>
where
    L: Write,
{
    let mut payload = [0; 128];
    let payload_len = encode_error(code, diagnostic, &mut payload)
        .map_err(|_| SessionError::Protocol("ERROR diagnostic is too long"))?;
    write_frame(
        link,
        FrameHeader {
            kind: FrameKind::Error,
            flags: FLAG_END,
            id,
            payload_len: u32::try_from(payload_len)
                .map_err(|_| SessionError::Protocol("ERROR payload overflow"))?,
        },
        &payload[..payload_len],
    )
}

fn fail_protocol<L, E, T>(
    link: &mut L,
    id: u32,
    message: &'static str,
) -> Result<T, SessionError<E>>
where
    L: Write,
{
    send_error(link, id, ErrorCode::InvalidState, message)?;
    Err(SessionError::Protocol(message))
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read, Write};

    use dvd_p4_mmc::{Cdb, DataDirection, MmcCompletion, MmcRequest, SenseData};

    use super::*;

    #[derive(Default)]
    struct TestLink {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
        max_read: usize,
    }

    impl TestLink {
        fn new(input: Vec<u8>, max_read: usize) -> Self {
            Self {
                input: Cursor::new(input),
                output: Vec::new(),
                max_read,
            }
        }
    }

    impl Read for TestLink {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let limit = buffer.len().min(self.max_read);
            self.input.read(&mut buffer[..limit])
        }
    }

    impl Write for TestLink {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct InquiryTransport {
        expected: MmcRequest,
        response: [u8; 36],
    }

    impl MmcTransport for InquiryTransport {
        type Error = io::Error;

        fn execute(
            &mut self,
            request: MmcRequest,
            data: &mut [u8],
        ) -> Result<MmcCompletion, Self::Error> {
            assert_eq!(request, self.expected);
            data.copy_from_slice(&self.response);
            Ok(MmcCompletion {
                scsi_status: 0,
                host_status: 0,
                driver_status: 0,
                residual: 0,
                duration_ms: 7,
                sense: SenseData::EMPTY,
            })
        }
    }

    fn append_frame(bytes: &mut Vec<u8>, kind: FrameKind, flags: u16, id: u32, payload: &[u8]) {
        let header = FrameHeader {
            kind,
            flags,
            id,
            payload_len: u32::try_from(payload.len()).unwrap(),
        };
        bytes.extend_from_slice(&header.encode());
        bytes.extend_from_slice(payload);
    }

    #[test]
    fn inquiry_session_survives_single_byte_link_reads() {
        let request = MmcRequest::new(
            Cdb::new(&[0x12, 0, 0, 0, 36, 0]).unwrap(),
            DataDirection::FromDrive,
            36,
            10_000,
        );
        let mut input = Vec::new();
        append_frame(
            &mut input,
            FrameKind::Hello,
            0,
            0,
            &SessionLimits::M0.encode(),
        );
        append_frame(
            &mut input,
            FrameKind::MmcRequest,
            FLAG_END,
            9,
            &WireMmcRequest { lun: 0, request }.encode(),
        );
        let mut response = [0; 36];
        response[..8].copy_from_slice(b"DVDP4M0 ");
        let mut link = TestLink::new(input, 1);
        let mut transport = InquiryTransport {
            expected: request,
            response,
        };

        assert_eq!(
            serve_m0(&mut link, &mut transport).unwrap(),
            SessionEnd::PeerClosed
        );

        let mut output = Cursor::new(link.output);
        let capabilities = read_frame::<_, io::Error>(&mut output).unwrap().unwrap();
        assert_eq!(capabilities.header.kind, FrameKind::Capabilities);
        assert_eq!(capabilities.payload, SessionLimits::M0.encode());
        let data = read_frame::<_, io::Error>(&mut output).unwrap().unwrap();
        assert_eq!(data.header.kind, FrameKind::MmcData);
        assert_eq!(data.header.flags, FLAG_END);
        assert_eq!(decode_data(&data.payload).unwrap().data, response);
        let completion = read_frame::<_, io::Error>(&mut output).unwrap().unwrap();
        assert_eq!(completion.header.kind, FrameKind::MmcComplete);
        assert_eq!(completion.header.flags, FLAG_END);
        assert_eq!(completion.payload[12], 7);
        assert!(read_frame::<_, io::Error>(&mut output).unwrap().is_none());
    }

    #[test]
    fn rejects_a_noncontiguous_write_before_calling_backend() {
        struct NeverTransport;
        impl MmcTransport for NeverTransport {
            type Error = io::Error;

            fn execute(
                &mut self,
                _request: MmcRequest,
                _data: &mut [u8],
            ) -> Result<MmcCompletion, Self::Error> {
                panic!("invalid request reached backend")
            }
        }

        let request = MmcRequest::new(
            Cdb::new(&[0x2a, 0, 0, 0, 0, 0, 0, 0, 1, 0]).unwrap(),
            DataDirection::ToDrive,
            4,
            10_000,
        );
        let mut input = Vec::new();
        append_frame(
            &mut input,
            FrameKind::Hello,
            0,
            0,
            &SessionLimits::M0.encode(),
        );
        append_frame(
            &mut input,
            FrameKind::MmcRequest,
            FLAG_END,
            3,
            &WireMmcRequest { lun: 0, request }.encode(),
        );
        append_frame(
            &mut input,
            FrameKind::MmcData,
            FLAG_END,
            3,
            &[1, 0, 0, 0, 1, 2, 3],
        );
        let mut link = TestLink::new(input, 2);

        let error = serve_m0(&mut link, &mut NeverTransport).unwrap_err();
        assert!(matches!(
            error,
            SessionError::Protocol("MMC_DATA offset is not contiguous")
        ));
    }
}
