//! M0 client for an MMC drive exposed by the host companion.

#![cfg_attr(feature = "playback-proxy", allow(dead_code))]

use std::{
    fmt,
    io::{self, Read, Write},
    thread,
    time::Duration,
};

use dvd_p4_media_io::BlockDevice;
use dvd_p4_mmc::wire::{
    ErrorCode, FLAG_END, FrameHeader, FrameKind, HEADER_LEN, MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES,
    MAX_MMC_TRANSFER, SessionLimits, WireError, WireMmcRequest, decode_completion, decode_data,
    decode_error, encode_data,
};
use dvd_p4_mmc::{
    DataDirection, DvdMmcDevice, MmcCompletion, MmcDeviceError, MmcRequest, MmcTransport,
};
use dvd_p4_mpeg_ps::{Event as PsEvent, MAX_UNIT_BYTES, ProgramStreamParser, Status as PsStatus};
use dvd_p4_udf::{UdfError, UdfReader};

use crate::usb_cdc::UsbCdc;

const MEDIA_RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// Installs the P4 link, probes the remote drive, and records physical-sector
/// evidence for the first and UDF-anchor LBAs.
///
/// A link or protocol failure ends the session: the firmware waits for the
/// host to drop DTR, then renegotiates from a clean input stream. A media
/// failure retries on the same session.
pub(crate) fn run() -> ! {
    let mut link = UsbCdc::install().expect("install USB-OTG TinyUSB MMC proxy link");
    loop {
        log::info!("mmc_proxy waiting_for_host protocol=1 interface=usb-otg-tinyusb-cdc");
        link.wait_connected();
        match link.discard_input() {
            Ok(discarded) => log::info!("mmc_proxy link_ready discarded_bytes={discarded}"),
            Err(error) => {
                log::warn!("mmc_proxy link_reset_failed error={error}");
                link.wait_session_end();
                continue;
            }
        }
        let mut transport = RemoteMmcTransport::new(link);
        let outcome = match transport.handshake() {
            Ok(()) => probe_until_media(&mut transport),
            Err(error) => {
                log::warn!("mmc_proxy handshake_failed error={error}");
                Err(ProbeFailure::Link)
            }
        };
        link = transport.into_link();
        match outcome {
            Ok(()) => break,
            Err(ProbeFailure::Link) => {
                log::warn!("mmc_proxy session_lost");
                link.discard_output();
                link.wait_session_end();
            }
            Err(ProbeFailure::Media) => unreachable!("media failures retry on the same link"),
        }
    }
    loop {
        thread::sleep(Duration::from_secs(60));
    }
}

/// Why a probe stopped, split by whether the host link can be reused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProbeFailure {
    Link,
    Media,
}

fn classify<E>(error: &MmcDeviceError<E>) -> ProbeFailure {
    if matches!(error, MmcDeviceError::Transport(_)) {
        ProbeFailure::Link
    } else {
        ProbeFailure::Media
    }
}

fn classify_udf<E>(error: &UdfError<MmcDeviceError<E>>) -> ProbeFailure {
    match error {
        UdfError::Device(error) => classify(error),
        _ => ProbeFailure::Media,
    }
}

fn probe_until_media<T>(transport: &mut T) -> Result<(), ProbeFailure>
where
    T: MmcTransport,
    T::Error: fmt::Debug,
{
    loop {
        match run_media_probe(transport) {
            Err(ProbeFailure::Media) => thread::sleep(MEDIA_RETRY_INTERVAL),
            outcome => return outcome,
        }
    }
}

fn run_media_probe<T>(transport: &mut T) -> Result<(), ProbeFailure>
where
    T: MmcTransport,
    T::Error: fmt::Debug,
{
    let mut drive = match DvdMmcDevice::probe(transport) {
        Ok(drive) => drive,
        Err(error) => {
            log::warn!("mmc_proxy waiting_for_media error={error:?}");
            return Err(classify(&error));
        }
    };
    let block_count = drive.block_count().expect("MMC capacity is known");
    log::info!("mmc_proxy drive_ready block_size=2048 block_count={block_count}");

    if let Err(error) = trace_sector(&mut drive, 0) {
        log::warn!("mmc_proxy sector_read_failed lba=0 error={error:?}");
        return Err(classify(&error));
    }
    if block_count > 256
        && let Err(error) = trace_sector(&mut drive, 256)
    {
        log::warn!("mmc_proxy sector_read_failed lba=256 error={error:?}");
        return Err(classify(&error));
    }
    log::info!("mmc_proxy M0_COMPLETE sectors=physical status=verified");

    let mut udf = match UdfReader::mount(drive) {
        Ok(udf) => udf,
        Err(error) => {
            log::warn!("mmc_proxy udf_mount_failed error={error:?}");
            return Err(classify_udf(&error));
        }
    };
    let ifo = match udf.find(&["VIDEO_TS", "VIDEO_TS.IFO"]) {
        Ok(ifo) => ifo,
        Err(error) => {
            log::warn!("mmc_proxy udf_lookup_failed error={error:?}");
            return Err(classify_udf(&error));
        }
    };
    let mut ifo_sector = [0_u8; 2_048];
    if let Err(error) = udf.read_file_blocks(ifo, 0, &mut ifo_sector) {
        log::warn!("mmc_proxy udf_read_failed error={error:?}");
        return Err(classify_udf(&error));
    }
    log::info!(
        "udf_file path=VIDEO_TS/VIDEO_TS.IFO lba={} bytes={} extent_bytes={} first_sector_fnv1a64={:#018x}",
        ifo.first_lba.0,
        ifo.information_length,
        ifo.extent_length,
        fnv1a64(&ifo_sector)
    );
    log::info!("mmc_proxy M1_COMPLETE filesystem=udf-1.02 status=verified");
    let vob = match udf.find(&["VIDEO_TS", "VTS_01_1.VOB"]) {
        Ok(vob) => vob,
        Err(error) => {
            log::warn!("mmc_proxy vob_lookup_failed error={error:?}");
            return Err(classify_udf(&error));
        }
    };
    trace_program_stream(&mut udf, vob)
}

fn trace_program_stream<D, E>(
    udf: &mut UdfReader<D>,
    vob: dvd_p4_udf::UdfFile,
) -> Result<(), ProbeFailure>
where
    D: BlockDevice<Error = MmcDeviceError<E>>,
    E: fmt::Debug,
{
    let mut storage = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut storage);
    let mut sector = [0_u8; 2_048];
    let mut packs = 0_u64;
    let mut video_packets = 0_u64;
    let mut private_packets = 0_u64;
    let mut video_bytes = 0_u64;
    let mut first_video_pts = None;
    let mut first_private_pts = None;

    for block in 0..vob.extent_blocks() {
        if let Err(error) = udf.read_file_blocks(vob, block, &mut sector) {
            log::warn!("mmc_proxy vob_read_failed block={block} error={error:?}");
            return Err(classify_udf(&error));
        }
        let file_offset = u64::from(block) * 2_048;
        let significant = usize::try_from(vob.information_length.saturating_sub(file_offset))
            .unwrap_or(usize::MAX)
            .min(sector.len());
        let mut offset = 0_usize;
        while offset < significant {
            let progress = parser.push(&sector[offset..significant]);
            offset += progress.consumed;
            match progress.status {
                PsStatus::NeedInput => break,
                PsStatus::Event(PsEvent::Pack { .. }) => packs += 1,
                PsStatus::Event(PsEvent::Video {
                    pts_90khz, payload, ..
                }) => {
                    video_packets += 1;
                    video_bytes += u64::try_from(payload.len()).unwrap_or(u64::MAX);
                    if first_video_pts.is_none() {
                        first_video_pts = pts_90khz;
                    }
                }
                PsStatus::Event(PsEvent::PrivateStream1 { pts_90khz, .. }) => {
                    private_packets += 1;
                    if first_private_pts.is_none() {
                        first_private_pts = pts_90khz;
                    }
                }
                PsStatus::Event(PsEvent::Skipped { .. } | PsEvent::Audio { .. } | PsEvent::End) => {
                }
                PsStatus::Error(error) => {
                    log::warn!("mmc_proxy program_stream_failed error={error:?}");
                    return Err(ProbeFailure::Media);
                }
            }
        }
    }
    if let Err(error) = parser.finish() {
        log::warn!("mmc_proxy program_stream_finish_failed error={error:?}");
        return Err(ProbeFailure::Media);
    }
    log::info!(
        "program_stream path=VIDEO_TS/VTS_01_1.VOB packs={packs} video_packets={video_packets} private_packets={private_packets} video_bytes={video_bytes} first_video_pts={first_video_pts:?} first_private_pts={first_private_pts:?}"
    );
    if video_packets == 0 {
        return Err(ProbeFailure::Media);
    }
    Ok(())
}

fn trace_sector<T>(drive: &mut DvdMmcDevice<T>, lba: u64) -> Result<(), MmcDeviceError<T::Error>>
where
    T: MmcTransport,
{
    let mut sector = [0_u8; 2_048];
    drive.read_exact_blocks(lba, &mut sector)?;
    log::info!(
        "mmc_sector lba={lba} bytes={} fnv1a64={:#018x} prefix={:02x?}",
        sector.len(),
        fnv1a64(&sector),
        &sector[..16]
    );
    Ok(())
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut digest = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        digest = (digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    digest
}

#[derive(Debug)]
enum RemoteError {
    Io(io::Error),
    Wire(WireError),
    Protocol(&'static str),
    Host { code: ErrorCode, diagnostic: String },
}

impl fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "P4 link I/O failed: {error}"),
            Self::Wire(error) => write!(formatter, "invalid host frame: {error:?}"),
            Self::Protocol(message) => write!(formatter, "host protocol violation: {message}"),
            Self::Host { code, diagnostic } => {
                write!(formatter, "host error ({code:?}): {diagnostic}")
            }
        }
    }
}

impl std::error::Error for RemoteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Wire(_) | Self::Protocol(_) | Self::Host { .. } => None,
        }
    }
}

impl From<io::Error> for RemoteError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<WireError> for RemoteError {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

struct RemoteMmcTransport<L> {
    link: L,
    next_id: u32,
}

impl<L: Read + Write> RemoteMmcTransport<L> {
    const fn new(link: L) -> Self {
        Self { link, next_id: 1 }
    }

    fn into_link(self) -> L {
        self.link
    }

    fn handshake(&mut self) -> Result<(), RemoteError> {
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::Hello,
                flags: 0,
                id: 0,
                payload_len: 8,
            },
            &SessionLimits::M0.encode(),
        )?;
        let capabilities = read_frame(&mut self.link)?;
        if capabilities.header.kind == FrameKind::Error {
            return Err(remote_host_error(&capabilities.payload)?);
        }
        if capabilities.header.kind != FrameKind::Capabilities
            || capabilities.header.flags != 0
            || capabilities.header.id != 0
        {
            return Err(RemoteError::Protocol("expected CAPABILITIES"));
        }
        let limits = SessionLimits::decode(&capabilities.payload)?;
        if limits.max_frame_payload < MAX_FRAME_PAYLOAD
            || limits.max_mmc_transfer < MAX_MMC_TRANSFER
        {
            return Err(RemoteError::Protocol("host limits do not support M0"));
        }
        Ok(())
    }

    fn allocate_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        id
    }
}

impl<L: Read + Write> MmcTransport for RemoteMmcTransport<L> {
    type Error = RemoteError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        if usize::try_from(request.transfer_len).ok() != Some(data.len())
            || request.transfer_len > MAX_MMC_TRANSFER
            || ((request.direction == DataDirection::None) != data.is_empty())
        {
            return Err(RemoteError::Protocol("invalid local MMC request"));
        }

        let id = self.allocate_id();
        let payload = WireMmcRequest { lun: 0, request }.encode();
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::MmcRequest,
                flags: FLAG_END,
                id,
                payload_len: u32::try_from(payload.len())
                    .map_err(|_| RemoteError::Protocol("request payload overflow"))?,
            },
            &payload,
        )?;
        if request.direction == DataDirection::ToDrive {
            send_data(&mut self.link, id, data)?;
        }

        let mut received = 0_usize;
        let mut saw_data_end = false;
        loop {
            let frame = read_frame(&mut self.link)?;
            if frame.header.id != id {
                return Err(RemoteError::Protocol("response identifier mismatch"));
            }
            match frame.header.kind {
                FrameKind::MmcData if request.direction == DataDirection::FromDrive => {
                    if saw_data_end {
                        return Err(RemoteError::Protocol("MMC_DATA arrived after END"));
                    }
                    let chunk = decode_data(&frame.payload)?;
                    if usize::try_from(chunk.offset).ok() != Some(received) {
                        return Err(RemoteError::Protocol("MMC_DATA offset is not contiguous"));
                    }
                    if chunk.data.is_empty() || chunk.data.len() > data.len() - received {
                        return Err(RemoteError::Protocol("invalid MMC_DATA chunk length"));
                    }
                    let next = received + chunk.data.len();
                    data[received..next].copy_from_slice(chunk.data);
                    received = next;
                    saw_data_end = frame.header.flags == FLAG_END;
                }
                FrameKind::MmcComplete => {
                    if frame.header.flags != FLAG_END {
                        return Err(RemoteError::Protocol("MMC_COMPLETE must set END"));
                    }
                    let completion = decode_completion(&frame.payload)?;
                    if completion.residual > request.transfer_len {
                        return Err(RemoteError::Protocol("completion residual exceeds request"));
                    }
                    let valid_len = usize::try_from(request.transfer_len - completion.residual)
                        .map_err(|_| RemoteError::Protocol("valid length does not fit target"))?;
                    if request.direction == DataDirection::FromDrive
                        && (received != valid_len || (received != 0 && !saw_data_end))
                    {
                        return Err(RemoteError::Protocol(
                            "MMC_DATA length disagrees with completion",
                        ));
                    }
                    if request.direction != DataDirection::FromDrive && received != 0 {
                        return Err(RemoteError::Protocol("unexpected response data"));
                    }
                    return Ok(completion);
                }
                FrameKind::Error => return Err(remote_host_error(&frame.payload)?),
                _ => return Err(RemoteError::Protocol("unexpected response frame")),
            }
        }
    }
}

struct IncomingFrame {
    header: FrameHeader,
    payload: Vec<u8>,
}

fn read_frame(link: &mut impl Read) -> Result<IncomingFrame, RemoteError> {
    let mut header_bytes = [0; HEADER_LEN];
    link.read_exact(&mut header_bytes)?;
    let header = FrameHeader::decode(&header_bytes)?;
    let payload_len = usize::try_from(header.payload_len)
        .map_err(|_| RemoteError::Protocol("payload length does not fit target"))?;
    let mut payload = vec![0; payload_len];
    link.read_exact(&mut payload)?;
    Ok(IncomingFrame { header, payload })
}

fn write_frame(
    link: &mut impl Write,
    header: FrameHeader,
    payload: &[u8],
) -> Result<(), RemoteError> {
    if usize::try_from(header.payload_len).ok() != Some(payload.len())
        || payload.len() > MAX_FRAME_PAYLOAD as usize
    {
        return Err(RemoteError::Protocol("outgoing frame length mismatch"));
    }
    link.write_all(&header.encode())?;
    link.write_all(payload)?;
    link.flush()?;
    Ok(())
}

fn send_data(link: &mut impl Write, id: u32, data: &[u8]) -> Result<(), RemoteError> {
    for (index, chunk) in data.chunks(MAX_MMC_DATA_BYTES).enumerate() {
        let offset = index
            .checked_mul(MAX_MMC_DATA_BYTES)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(RemoteError::Protocol("MMC_DATA offset overflow"))?;
        let mut payload = vec![0; chunk.len() + 4];
        let payload_len = encode_data(offset, chunk, &mut payload)
            .map_err(|_| RemoteError::Protocol("MMC_DATA buffer is too short"))?;
        let is_final = usize::try_from(offset)
            .ok()
            .and_then(|value| value.checked_add(chunk.len()))
            == Some(data.len());
        write_frame(
            link,
            FrameHeader {
                kind: FrameKind::MmcData,
                flags: if is_final { FLAG_END } else { 0 },
                id,
                payload_len: u32::try_from(payload_len)
                    .map_err(|_| RemoteError::Protocol("MMC_DATA payload overflow"))?,
            },
            &payload[..payload_len],
        )?;
    }
    Ok(())
}

fn remote_host_error(payload: &[u8]) -> Result<RemoteError, RemoteError> {
    let (code, diagnostic) = decode_error(payload)?;
    Ok(RemoteError::Host {
        code,
        diagnostic: String::from_utf8_lossy(diagnostic).into_owned(),
    })
}
