//! USB companion adapter for the P4 playback engine.
use crate::playback_engine::BackendError as RemoteError;
use crate::psram::PsramBuffer;
use crate::{playback_engine::*, usb_cdc::UsbCdc};
use dvd_p4_companion_protocol::PayloadCodec;
use dvd_p4_companion_protocol::{
    AUDIO_DATA_PREFIX_LEN, AudioConfig, Capabilities, ChapterSelection, Clock, Credit,
    CreditStream, ERROR_PREFIX_LEN, EndReason, EndStream, ErrorCode, FLAG_END, FrameHeader,
    FrameKind, HEADER_LEN, MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES, MAX_MMC_TRANSFER, MmcWireError,
    ProtocolError, SelectionResult, VideoConfig, VideoFrame, WireMmcRequest, decode_error,
    decode_mmc_completion, encode_audio_data, encode_error, encode_mmc_data,
};
use dvd_p4_mmc::{DataDirection, MmcCompletion, MmcRequest, MmcTransport};
use dvd_p4_mpeg2::FrameLayout;
use dvd_p4_player_core::control::{CommandOutcome, PlaybackControl, RestartKind};
use dvd_p4_player_core::presentation::{
    AudioSelection, AudioSelectionResult, OverlayState, PauseState, PlayerCommand, SeekPosition,
    SubtitleSelection, SubtitleSelectionResult,
};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::Instant,
};

static AUDIO_UNDERRUNS: AtomicU32 = AtomicU32::new(0);
static VIDEO_SENDER_WAIT_US: AtomicU32 = AtomicU32::new(0);

pub(crate) fn take_video_sender_wait_us() -> u32 {
    VIDEO_SENDER_WAIT_US.swap(0, Ordering::Relaxed)
}
/// Installs the unified link and runs the pipelined A/V integration
/// path through its MMC and A/V substreams.
///
/// A link or protocol failure ends the session generation: the firmware waits
/// for the host to drop DTR, then renegotiates from a clean input stream. A
/// media failure retries on the same session.
///
/// The pipeline runs on two tasks. The main task decodes MPEG-2 into pooled
/// YUV frames on core 0; a lower-priority link thread reads the disc ahead of
/// the decoder and transmits finished frames. The decode task outranks the link
/// task and owns core 0, so the scheduler runs the link on core 1 and the two
/// overlap. (Measured: the link runs on core 1 about 94% of the time.)
pub(crate) fn run() -> ! {
    set_task_priority(DECODE_TASK_PRIORITY);
    let link = UsbCdc::install().expect("install USB-OTG TinyUSB playback link");
    loop {
        AUDIO_UNDERRUNS.store(0, Ordering::Relaxed);
        log::info!("playback_proxy waiting_for_host interface=usb-otg-tinyusb-cdc");
        link.wait_connected();
        match link.discard_input() {
            Ok(discarded) => log::info!("playback_proxy link_ready discarded_bytes={discarded}"),
            Err(error) => {
                log::warn!("playback_proxy link_reset_failed error={error}");
                thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
        }
        let mut transport = RemoteMmcTransport::new(link);
        crate::memory::sample("session_start");
        let outcome = match transport.handshake() {
            Ok((control, first_play)) => match transport.enable_video_sender() {
                Ok(()) => run_session(
                    PlaybackSession::new(transport, control).with_first_play(first_play),
                ),
                Err(error) => Err(SessionFailure::Link(error)),
            },
            Err(error) => Err(SessionFailure::Link(error)),
        };
        match outcome {
            Ok(report) => {
                let (internal_free_min, internal_largest_min) = crate::memory::minimums();
                log::info!(
                    "playback_proxy AV_COMPLETE vob_files={} decoded_frames={} frames={} dropped_frames={} private_packets={} audio_frames={} audio_underruns={} credit_wait_ms={} usb_stall_ms={} audio_queue_min={} audio_queue_below_reserve={} internal_free_min={} internal_largest_min={} uart_dropped={} uart_peak={} status=complete",
                    report.vob_files,
                    report.decoded_frames,
                    report.frames,
                    report.dropped_frames,
                    report.private_packets,
                    report.audio_frames,
                    AUDIO_UNDERRUNS.load(Ordering::Relaxed),
                    report.video_credit_wait_ms,
                    UsbCdc::stall_millis(),
                    report.audio_queue_min.unwrap_or(0),
                    report.audio_queue_below_reserve,
                    internal_free_min,
                    internal_largest_min,
                    crate::async_log::dropped(),
                    crate::async_log::peak_pending(),
                );
                link.wait_session_end_for(std::time::Duration::from_secs(3));
            }
            Err(error) => {
                log::warn!("playback_proxy session_lost error={error}");
                log::info!(
                    "uart_log dropped={} peak_pending={}",
                    crate::async_log::dropped(),
                    crate::async_log::peak_pending()
                );
                report_failure(link, &error);
                link.discard_output();
                link.wait_session_end_for(std::time::Duration::from_secs(3));
            }
        }
    }
}

impl From<ProtocolError> for RemoteError {
    fn from(error: ProtocolError) -> Self {
        Self::Malformed(format!("frame: {error:?}"))
    }
}

impl From<MmcWireError> for RemoteError {
    fn from(error: MmcWireError) -> Self {
        Self::Malformed(format!("MMC payload: {error:?}"))
    }
}

struct RemoteMmcTransport<L> {
    link: L,
    video_sender: Option<VideoSender>,
    next_mmc_id: u32,
    next_audio_id: u32,
    next_video_id: u32,
    last_clock: Option<Clock>,
    audio_credit: u32,
    video_credit: u32,
    audio_epoch: Option<u32>,
    audio_config: Option<AudioConfig>,
    video_epoch: Option<u32>,
    last_control_id: u32,
    first_play: bool,
    menu_input: bool,
    overlay_reuse: bool,
    surround_formats: u8,
    overlay_generation: Option<u64>,
    overlay_rectangle: Option<dvd_p4_companion_protocol::overlay::OverlayRect>,
    overlay_reference_id: u32,
    overlay_refresh: Arc<AtomicBool>,
    nav_input: Arc<Mutex<VecDeque<dvd_p4_companion_protocol::NavInput>>>,
    nav_paused: Arc<AtomicBool>,
    root_menu_allowed: Arc<AtomicBool>,
    menu_interrupt: Arc<AtomicBool>,
}

struct VideoSendJob {
    metadata: VideoFrame,
    frame: FrameToSend,
}

enum TxJob {
    Video(VideoSendJob),
    MmcRequest { id: u32, request: MmcRequest },
    Audio { id: u32, payload: PsramBuffer },
}

struct PumpingLink<'a> {
    link: UsbCdc,
    jobs: &'a Receiver<TxJob>,
    mmc_completed: &'a SyncSender<Result<(), RemoteError>>,
    audio_completed: &'a SyncSender<Result<(), RemoteError>>,
}

impl Read for PumpingLink<'_> {
    fn read(&mut self, _destination: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other(
            "video writer cannot read the CDC link",
        ))
    }
}

impl Write for PumpingLink<'_> {
    fn write(&mut self, source: &[u8]) -> std::io::Result<usize> {
        self.link.write(source)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.link.flush()?;
        match self.jobs.try_recv() {
            Ok(TxJob::MmcRequest { id, request }) => {
                let result = write_mmc_request(&mut self.link, id, request);
                self.mmc_completed
                    .send(result)
                    .map_err(|_| std::io::Error::other("MMC requester stopped"))?;
            }
            Ok(TxJob::Audio { id, payload }) => {
                let result = write_audio_frame(&mut self.link, id, payload.as_ref());
                self.audio_completed
                    .send(result)
                    .map_err(|_| std::io::Error::other("audio sender stopped"))?;
            }
            Ok(TxJob::Video(_)) => {
                return Err(std::io::Error::other("overlapping video write"));
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
        Ok(())
    }
}

fn write_mmc_request(
    link: &mut impl Write,
    id: u32,
    request: MmcRequest,
) -> Result<(), RemoteError> {
    let payload = WireMmcRequest { lun: 0, request }.encode();
    write_frame(
        link,
        FrameHeader {
            kind: FrameKind::MmcRequest,
            flags: FLAG_END,
            id,
            payload_len: u32::try_from(payload.len())
                .map_err(|_| RemoteError::InvalidState("request payload overflow"))?,
        },
        &payload,
    )
}

fn write_audio_frame(link: &mut impl Write, id: u32, payload: &[u8]) -> Result<(), RemoteError> {
    write_frame(
        link,
        FrameHeader {
            kind: FrameKind::AudioData,
            flags: FLAG_END,
            id,
            payload_len: u32::try_from(payload.len())
                .map_err(|_| RemoteError::InvalidState("audio payload overflow"))?,
        },
        payload,
    )
}

/// One writer lives for a host session. The zero-depth job channel allows
/// one picture in flight without adding a video queue or copying its pixels.
struct VideoSender {
    jobs: Option<SyncSender<TxJob>>,
    completed: Receiver<Result<(), RemoteError>>,
    mmc_completed: Receiver<Result<(), RemoteError>>,
    audio_completed: Receiver<Result<(), RemoteError>>,
    worker: Option<thread::JoinHandle<()>>,
    pending: bool,
    audio_pending: bool,
}

impl VideoSender {
    fn spawn(
        link: UsbCdc,
        overlay_reuse: bool,
        overlay_refresh: Arc<AtomicBool>,
    ) -> Result<Self, RemoteError> {
        let (jobs, pending_jobs) = mpsc::sync_channel::<TxJob>(0);
        let (completed_tx, completed) = mpsc::sync_channel(1);
        let (mmc_completed_tx, mmc_completed) = mpsc::sync_channel(1);
        let (audio_completed_tx, audio_completed) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("p4-video-writer".into())
            .stack_size(16 * 1024)
            .spawn(move || {
                set_task_priority(LINK_TASK_PRIORITY);
                let pumping_link = PumpingLink {
                    link,
                    jobs: &pending_jobs,
                    mmc_completed: &mmc_completed_tx,
                    audio_completed: &audio_completed_tx,
                };
                let mut remote = RemoteMmcTransport::new(pumping_link);
                remote.overlay_reuse = overlay_reuse;
                remote.overlay_refresh = overlay_refresh;
                let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
                while let Ok(job) = pending_jobs.recv() {
                    let job = match job {
                        TxJob::Video(job) => job,
                        TxJob::MmcRequest { id, request } => {
                            let result = write_mmc_request(&mut remote.link.link, id, request);
                            if mmc_completed_tx.send(result).is_err() {
                                break;
                            }
                            continue;
                        }
                        TxJob::Audio { id, payload } => {
                            let result =
                                write_audio_frame(&mut remote.link.link, id, payload.as_ref());
                            if audio_completed_tx.send(result).is_err() {
                                break;
                            }
                            continue;
                        }
                    };
                    if remote.video_epoch != Some(job.metadata.epoch) {
                        remote.video_epoch = Some(job.metadata.epoch);
                        remote.next_video_id = 1;
                        remote.overlay_generation = None;
                        remote.overlay_rectangle = None;
                        remote.overlay_reference_id = 0;
                    }
                    remote.video_credit = 1;
                    let frame = job.frame;
                    let result = RemotePorts {
                        remote: &mut remote,
                        control: &mut control,
                    }
                    .send_video(
                        job.metadata,
                        frame.layout,
                        frame.pooled.as_ref(),
                        frame.captions.as_deref(),
                        frame
                            .overlay
                            .as_deref()
                            .map_or(&[], |pixels| pixels.as_ref()),
                        frame.overlay_generation,
                    );
                    if completed_tx.send(result).is_err() {
                        break;
                    }
                }
            })
            .map_err(RemoteError::Io)?;
        Ok(Self {
            jobs: Some(jobs),
            completed,
            mmc_completed,
            audio_completed,
            worker: Some(worker),
            pending: false,
            audio_pending: false,
        })
    }

    fn wait(&mut self) -> Result<(), RemoteError> {
        if self.pending {
            let result = self
                .completed
                .recv()
                .map_err(|_| RemoteError::InvalidState("video writer stopped"))?;
            self.pending = false;
            result?;
        }
        self.wait_audio()?;
        Ok(())
    }

    fn wait_audio(&mut self) -> Result<(), RemoteError> {
        if self.audio_pending {
            let result = self
                .audio_completed
                .recv()
                .map_err(|_| RemoteError::InvalidState("audio writer stopped"))?;
            self.audio_pending = false;
            result?;
        }
        Ok(())
    }

    fn poll(&mut self) -> Result<bool, RemoteError> {
        if self.pending {
            match self.completed.try_recv() {
                Ok(result) => {
                    self.pending = false;
                    result?;
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(false),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(RemoteError::InvalidState("video writer stopped"));
                }
            }
        }
        if self.audio_pending {
            match self.audio_completed.try_recv() {
                Ok(result) => {
                    self.audio_pending = false;
                    result?;
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(false),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(RemoteError::InvalidState("audio writer stopped"));
                }
            }
        }
        Ok(true)
    }

    fn submit(&mut self, job: VideoSendJob) -> Result<(), RemoteError> {
        self.wait()?;
        self.jobs
            .as_ref()
            .ok_or(RemoteError::InvalidState("video writer closed"))?
            .send(TxJob::Video(job))
            .map_err(|_| RemoteError::InvalidState("video writer stopped"))?;
        self.pending = true;
        Ok(())
    }

    fn send_mmc_request(&mut self, id: u32, request: MmcRequest) -> Result<(), RemoteError> {
        self.wait_audio()?;
        self.jobs
            .as_ref()
            .ok_or(RemoteError::InvalidState("video writer closed"))?
            .send(TxJob::MmcRequest { id, request })
            .map_err(|_| RemoteError::InvalidState("video writer stopped"))?;
        self.mmc_completed
            .recv()
            .map_err(|_| RemoteError::InvalidState("video writer stopped"))??;
        Ok(())
    }

    fn send_audio_frame(&mut self, id: u32, payload: PsramBuffer) -> Result<(), RemoteError> {
        self.wait_audio()?;
        self.jobs
            .as_ref()
            .ok_or(RemoteError::InvalidState("video writer closed"))?
            .send(TxJob::Audio { id, payload })
            .map_err(|_| RemoteError::InvalidState("video writer stopped"))?;
        self.audio_pending = true;
        Ok(())
    }
}

impl Drop for VideoSender {
    fn drop(&mut self) {
        let _ = self.wait();
        self.jobs.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl<L: Read + Write> RemoteMmcTransport<L> {
    fn new(link: L) -> Self {
        Self {
            link,
            video_sender: None,
            next_mmc_id: 1,
            next_audio_id: 1,
            next_video_id: 1,
            last_clock: None,
            audio_credit: 0,
            video_credit: 0,
            audio_epoch: None,
            audio_config: None,
            video_epoch: None,
            last_control_id: 0,
            first_play: false,
            menu_input: false,
            overlay_reuse: false,
            surround_formats: 0,
            overlay_generation: None,
            overlay_rectangle: None,
            overlay_reference_id: 0,
            overlay_refresh: Arc::new(AtomicBool::new(false)),
            nav_input: Arc::new(Mutex::new(VecDeque::new())),
            nav_paused: Arc::new(AtomicBool::new(false)),
            root_menu_allowed: Arc::new(AtomicBool::new(true)),
            menu_interrupt: Arc::new(AtomicBool::new(false)),
        }
    }

    fn handshake(&mut self) -> Result<(PlaybackControl, bool), RemoteError> {
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::Hello,
                flags: FLAG_END,
                id: 0,
                payload_len: u32::try_from(Capabilities::LEN)
                    .map_err(|_| RemoteError::InvalidState("capability length overflow"))?,
            },
            &Capabilities {
                features: Capabilities::M3.features
                    | dvd_p4_companion_protocol::features::FIRST_PLAY
                    | dvd_p4_companion_protocol::features::MENU_INPUT
                    | dvd_p4_companion_protocol::features::OVERLAY_REUSE,
                ..Capabilities::M3
            }
            .encode(),
        )?;
        let capabilities = read_frame(&mut self.link)?;
        if capabilities.header.kind == FrameKind::Error {
            return Err(remote_host_error(&capabilities.payload)?);
        }
        if capabilities.header.kind != FrameKind::Capabilities
            || capabilities.header.flags != FLAG_END
            || capabilities.header.id != 0
        {
            return Err(RemoteError::InvalidState("expected CAPABILITIES"));
        }
        let capabilities = Capabilities::decode(&capabilities.payload)?;
        if capabilities.features & dvd_p4_companion_protocol::features::M3
            != dvd_p4_companion_protocol::features::M3
            || capabilities.max_frame_payload < MAX_FRAME_PAYLOAD
            || capabilities.max_mmc_transfer < MAX_MMC_TRANSFER
        {
            return Err(RemoteError::InvalidState("host limits do not support M3"));
        }
        let control = PlaybackControl::with_audio(capabilities.selection, capabilities.audio_track)
            .map_err(|_| RemoteError::InvalidState("invalid initial audio track"))?;
        self.first_play =
            capabilities.features & dvd_p4_companion_protocol::features::FIRST_PLAY != 0;
        self.menu_input =
            capabilities.features & dvd_p4_companion_protocol::features::MENU_INPUT != 0;
        if self.first_play != self.menu_input {
            return Err(RemoteError::InvalidState(
                "first-play menu input capability mismatch",
            ));
        }
        self.overlay_reuse =
            capabilities.features & dvd_p4_companion_protocol::features::OVERLAY_REUSE != 0;
        self.surround_formats = capabilities.surround_formats;
        Ok((control, self.first_play))
    }
}

impl RemoteMmcTransport<UsbCdc> {
    fn enable_video_sender(&mut self) -> Result<(), RemoteError> {
        self.video_sender = Some(VideoSender::spawn(
            self.link,
            self.overlay_reuse,
            Arc::clone(&self.overlay_refresh),
        )?);
        Ok(())
    }
}

/// Temporary access to a link and the state owned by the playback engine.
struct RemotePorts<'a, L> {
    remote: &'a mut RemoteMmcTransport<L>,
    control: &'a mut PlaybackControl,
}
impl<L> std::ops::Deref for RemotePorts<'_, L> {
    type Target = RemoteMmcTransport<L>;
    fn deref(&self) -> &Self::Target {
        self.remote
    }
}
impl<L> std::ops::DerefMut for RemotePorts<'_, L> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.remote
    }
}
impl<L: Read + Write> SessionAdapter for RemoteMmcTransport<L> {
    fn supports_surround(&self, sample_rate: u32, bits: u8) -> bool {
        self.surround_formats & Capabilities::surround_format_bit(sample_rate, bits) != 0
    }
    fn menu_interrupt_requested(&self) -> bool {
        self.menu_interrupt.load(Ordering::Acquire)
    }
    fn menu_interrupt_signal(&self) -> Option<Arc<AtomicBool>> {
        Some(Arc::clone(&self.menu_interrupt))
    }
    fn nav_input_queue(&self) -> Option<Arc<Mutex<VecDeque<dvd_p4_companion_protocol::NavInput>>>> {
        Some(Arc::clone(&self.nav_input))
    }
    fn nav_paused(&self) -> Option<Arc<AtomicBool>> {
        Some(Arc::clone(&self.nav_paused))
    }
    fn root_menu_allowed(&self) -> Option<Arc<AtomicBool>> {
        Some(Arc::clone(&self.root_menu_allowed))
    }
    fn bind<'a>(
        &'a mut self,
        control: &'a mut PlaybackControl,
    ) -> impl DriveBackend + OutputBackend + ControlBackend + 'a {
        RemotePorts {
            remote: self,
            control,
        }
    }
    fn audio_capacity(&self) -> u32 {
        self.audio_credit
    }
    fn audio_buffered_frames(&self) -> Option<u32> {
        self.last_clock.map(|clock| clock.queued_frames)
    }
    fn video_capacity(&self) -> u32 {
        self.video_credit
    }
    fn video_writer_idle(&self) -> bool {
        self.video_sender
            .as_ref()
            .is_none_or(|sender| !sender.pending && !sender.audio_pending)
    }
    fn audio_packet_frames(&self) -> usize {
        let bytes = self
            .audio_config
            .map_or(4, |config| config.bytes_per_frame());
        (MAX_FRAME_PAYLOAD as usize - dvd_p4_companion_protocol::AUDIO_DATA_PREFIX_LEN) / bytes
    }
}
impl<L: Read + Write> RemotePorts<'_, L> {
    fn wait_video_sender(&mut self) -> Result<(), RemoteError> {
        if let Some(sender) = self.video_sender.as_mut() {
            if sender.pending || sender.audio_pending {
                let started = Instant::now();
                let result = sender.wait();
                let micros = u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX);
                VIDEO_SENDER_WAIT_US.fetch_add(micros, Ordering::Relaxed);
                result?;
            } else {
                sender.wait()?;
            }
        }
        Ok(())
    }

    fn allocate_mmc_id(&mut self) -> u32 {
        allocate_id(&mut self.next_mmc_id)
    }

    fn begin_mmc(&mut self, request: MmcRequest, data: &[u8]) -> Result<u32, RemoteError> {
        if usize::try_from(request.transfer_len).ok() != Some(data.len())
            || request.transfer_len > MAX_MMC_TRANSFER
            || ((request.direction == DataDirection::None) != data.is_empty())
        {
            return Err(RemoteError::InvalidState("invalid local MMC request"));
        }
        let id = self.allocate_mmc_id();
        if request.direction == DataDirection::FromDrive
            && let Some(sender) = self.video_sender.as_mut()
        {
            sender.send_mmc_request(id, request)?;
            return Ok(id);
        }
        self.wait_video_sender()?;
        write_mmc_request(&mut self.link, id, request)?;
        if request.direction == DataDirection::ToDrive {
            send_data(&mut self.link, id, data)?;
        }
        Ok(id)
    }

    fn finish_mmc(
        &mut self,
        id: u32,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, RemoteError> {
        let mut received = 0_usize;
        let mut saw_data_end = false;
        loop {
            let header = read_frame_header(&mut self.link).inspect_err(|_| {
                log::warn!("playback_proxy mmc_receive_failed id={id} received={received} request={request:?}");
            })?;
            if header.kind == FrameKind::MmcData && request.direction == DataDirection::FromDrive {
                if header.id != id {
                    return Err(RemoteError::InvalidState("response identifier mismatch"));
                }
                if saw_data_end {
                    return Err(RemoteError::InvalidState("MMC data arrived after END"));
                }
                let payload_len = usize::try_from(header.payload_len)
                    .map_err(|_| RemoteError::InvalidState("MMC data length overflow"))?;
                let chunk_len = payload_len
                    .checked_sub(4)
                    .ok_or(RemoteError::InvalidState("invalid MMC data chunk length"))?;
                if chunk_len == 0
                    || chunk_len > MAX_MMC_DATA_BYTES
                    || chunk_len > data.len().saturating_sub(received)
                {
                    return Err(RemoteError::InvalidState("invalid MMC data chunk length"));
                }
                let mut prefix = [0_u8; 4];
                self.link.read_exact(&mut prefix)?;
                if usize::try_from(u32::from_le_bytes(prefix)).ok() != Some(received) {
                    return Err(RemoteError::InvalidState(
                        "MMC data offset is not contiguous",
                    ));
                }
                let next = received + chunk_len;
                self.link.read_exact(&mut data[received..next])?;
                received = next;
                saw_data_end = header.flags == FLAG_END;
                continue;
            }
            let frame = read_frame_payload(&mut self.link, header)?;
            if self.accept_async(&frame)? {
                continue;
            }
            if frame.header.kind == FrameKind::Error {
                return Err(remote_host_error(&frame.payload)?);
            }
            if frame.header.id != id {
                return Err(RemoteError::InvalidState("response identifier mismatch"));
            }
            match frame.header.kind {
                FrameKind::MmcComplete => {
                    if frame.header.flags != FLAG_END {
                        return Err(RemoteError::InvalidState("MMC completion must set END"));
                    }
                    let completion = decode_mmc_completion(&frame.payload)?;
                    if completion.residual > request.transfer_len {
                        return Err(RemoteError::InvalidState(
                            "completion residual exceeds request",
                        ));
                    }
                    let valid_len = usize::try_from(request.transfer_len - completion.residual)
                        .map_err(|_| {
                            RemoteError::InvalidState("valid length does not fit target")
                        })?;
                    if request.direction == DataDirection::FromDrive
                        && (received != valid_len || (received != 0 && !saw_data_end))
                    {
                        return Err(RemoteError::InvalidState(
                            "MMC data length disagrees with completion",
                        ));
                    }
                    if request.direction != DataDirection::FromDrive && received != 0 {
                        return Err(RemoteError::InvalidState("unexpected response data"));
                    }
                    return Ok(completion);
                }
                _ => return Err(RemoteError::InvalidState("unexpected response frame")),
            }
        }
    }

    fn configure_audio(&mut self, config: AudioConfig) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        if !config.is_supported() {
            return Err(RemoteError::InvalidState("unsupported audio format"));
        }
        if self.audio_epoch.is_some_and(|epoch| config.epoch <= epoch) {
            return Err(RemoteError::InvalidState("audio epoch did not advance"));
        }
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::AudioConfig,
                flags: FLAG_END,
                id: 0,
                payload_len: AudioConfig::LEN as u32,
            },
            &config.encode(),
        )?;
        self.audio_epoch = Some(config.epoch);
        self.audio_config = Some(config);
        self.audio_credit = 0;
        self.next_audio_id = 1;
        self.last_clock = None;
        Ok(())
    }

    fn send_audio(
        &mut self,
        pts_90khz: u64,
        first_sample: u64,
        samples_le: &[u8],
    ) -> Result<(), RemoteError> {
        let config = self
            .audio_config
            .ok_or(RemoteError::InvalidState("audio data before configuration"))?;
        let frame_bytes = config.bytes_per_frame();
        if !samples_le.len().is_multiple_of(frame_bytes) || samples_le.is_empty() {
            return Err(RemoteError::InvalidState("invalid audio byte count"));
        }
        let max_frames = (MAX_FRAME_PAYLOAD as usize - AUDIO_DATA_PREFIX_LEN) / frame_bytes;
        for (chunk_index, chunk) in samples_le.chunks(max_frames * frame_bytes).enumerate() {
            let offset = chunk_index
                .checked_mul(max_frames)
                .ok_or(RemoteError::InvalidState("audio sample index overflow"))?;
            let offset = u64::try_from(offset)
                .map_err(|_| RemoteError::InvalidState("audio sample index overflow"))?;
            let chunk_first = first_sample
                .checked_add(offset)
                .ok_or(RemoteError::InvalidState("audio sample index overflow"))?;
            let pts_offset = u128::from(offset)
                .checked_mul(90_000)
                .and_then(|ticks| ticks.checked_add(u128::from(config.sample_rate / 2)))
                .ok_or(RemoteError::InvalidState("audio PTS overflow"))?
                / u128::from(config.sample_rate);
            let chunk_pts = pts_90khz
                .checked_add(
                    u64::try_from(pts_offset)
                        .map_err(|_| RemoteError::InvalidState("audio PTS overflow"))?,
                )
                .ok_or(RemoteError::InvalidState("audio PTS overflow"))?;
            let frames = u32::try_from(chunk.len() / frame_bytes)
                .map_err(|_| RemoteError::InvalidState("audio packet is too large"))?;
            #[cfg(feature = "playback-profile")]
            let credit_started = std::time::Instant::now();
            self.wait_for_credit(CreditStream::Audio, frames)?;
            #[cfg(feature = "playback-profile")]
            record_profile_elapsed(&AUDIO_CREDIT_WAIT_MICROS, credit_started);
            let length = AUDIO_DATA_PREFIX_LEN + chunk.len();
            let mut payload = PsramBuffer::try_allocate(length)
                .map_err(|error| RemoteError::Io(io::Error::other(error)))?;
            let encoded = encode_audio_data(
                config,
                chunk_pts,
                chunk_first,
                frames,
                chunk,
                payload.as_mut(),
            )?;
            debug_assert_eq!(encoded, length);
            let id = allocate_id(&mut self.next_audio_id);
            if let Some(sender) = self.video_sender.as_mut() {
                sender.send_audio_frame(id, payload)?;
            } else {
                write_audio_frame(&mut self.link, id, payload.as_ref())?;
            }
            self.audio_credit -= frames;
        }
        Ok(())
    }

    fn configure_video(&mut self, config: VideoConfig) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        if self.video_epoch.is_some_and(|epoch| config.epoch <= epoch) {
            return Err(RemoteError::InvalidState("video epoch did not advance"));
        }
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::VideoConfig,
                flags: FLAG_END,
                id: 0,
                payload_len: VideoConfig::LEN as u32,
            },
            &config.encode(),
        )?;
        self.video_epoch = Some(config.epoch);
        self.nav_input.lock().expect("navigation queue").clear();
        self.video_credit = 0;
        self.next_video_id = 1;
        self.overlay_generation = None;
        self.overlay_rectangle = None;
        self.overlay_reference_id = 0;
        Ok(())
    }

    fn send_video(
        &mut self,
        mut metadata: VideoFrame,
        layout: FrameLayout,
        storage: &[u8],
        captions: Option<&[dvd_p4_cea608::Screen; 4]>,
        overlay: &[u8],
        overlay_generation: Option<u64>,
    ) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        if self.video_epoch != Some(metadata.epoch) {
            return Err(RemoteError::InvalidState("video frame epoch mismatch"));
        }
        let expected = visible_frame_bytes(layout)?;
        if metadata.data_len != expected || storage.len() < layout.allocation_len() {
            return Err(RemoteError::InvalidState("video frame layout mismatch"));
        }
        let overlay_len = if metadata.picture_flags & VideoFrame::HAS_DVD_OVERLAY != 0 {
            usize::from(layout.visible_width) * usize::from(layout.visible_height) * 4
        } else {
            0
        };
        if overlay.len() != overlay_len
            || (metadata.picture_flags & VideoFrame::FORCED_DVD_OVERLAY != 0 && overlay_len == 0)
        {
            return Err(RemoteError::InvalidState("DVD overlay length or flags"));
        }
        use dvd_p4_companion_protocol::overlay::OverlayRect;
        let rectangle = if overlay.is_empty() {
            None
        } else {
            OverlayRect::bounds(overlay, layout.visible_width, layout.visible_height)?
        };
        if rectangle.is_none() {
            metadata.picture_flags &=
                !(VideoFrame::HAS_DVD_OVERLAY | VideoFrame::FORCED_DVD_OVERLAY);
        }
        #[cfg(feature = "playback-profile")]
        let credit_started = std::time::Instant::now();
        self.wait_for_credit(CreditStream::Video, 1)?;
        #[cfg(feature = "playback-profile")]
        record_profile_elapsed(&VIDEO_CREDIT_WAIT_MICROS, credit_started);
        let id = allocate_id(&mut self.next_video_id);
        let force_full_overlay = self.overlay_refresh.swap(false, Ordering::AcqRel);
        let reuse_overlay = rectangle.is_some_and(|rectangle| {
            self.overlay_reuse
                && !force_full_overlay
                && self.overlay_rectangle == Some(rectangle)
                && self.overlay_reference_id.checked_add(1) == Some(id)
                && overlay_generation.is_some()
                && self.overlay_generation == overlay_generation
                && !id.wrapping_sub(1).is_multiple_of(30)
        });
        #[cfg(feature = "playback-profile")]
        let frame_started = std::time::Instant::now();
        let prefix_len = VideoFrame::LEN + rectangle.map_or(0, |_| OverlayRect::LEN);
        let length = prefix_len
            + captions.map_or(0, |_| dvd_p4_companion_protocol::captions::SNAPSHOT_BYTES);
        if rectangle.is_none() && captions.is_none() {
            write_frame(
                &mut self.link,
                FrameHeader {
                    kind: FrameKind::VideoFrame,
                    flags: 0,
                    id,
                    payload_len: VideoFrame::LEN as u32,
                },
                &metadata.encode(),
            )?;
        } else {
            // Keep the four-screen snapshot out of the small internal heap.
            // Pixel transmission also needs a full protocol-frame scratch buffer.
            let mut payload = crate::psram::PsramBuffer::try_allocate(length)
                .map_err(|_| RemoteError::InvalidState("caption payload allocation"))?;
            payload.as_mut()[..VideoFrame::LEN].copy_from_slice(&metadata.encode());
            if let Some(rectangle) = rectangle {
                payload.as_mut()[VideoFrame::LEN..prefix_len].copy_from_slice(&rectangle.encode());
            }
            if let Some(screens) = captions {
                dvd_p4_companion_protocol::captions::encode(
                    screens,
                    &mut payload.as_mut()[prefix_len..],
                )?;
            }
            write_frame(
                &mut self.link,
                FrameHeader {
                    kind: FrameKind::VideoFrame,
                    flags: 0,
                    id,
                    payload_len: length as u32,
                },
                payload.as_ref(),
            )?;
        }
        #[cfg(feature = "playback-profile")]
        let metadata_us = frame_started.elapsed().as_micros();
        let remote = &mut *self.remote;
        send_visible_frame(&mut remote.link, id, layout, storage, expected)?;
        #[cfg(feature = "playback-profile")]
        let pixel_us = frame_started.elapsed().as_micros() - metadata_us;
        #[cfg(feature = "playback-profile")]
        if id.is_multiple_of(30) {
            log::debug!(
                "playback_profile video_phases metadata_us={} pixel_us={}",
                metadata_us,
                pixel_us,
            );
        }
        #[cfg(feature = "playback-profile")]
        let overlay_bytes = rectangle.map_or(0, |rect| rect.byte_len());
        #[cfg(feature = "playback-profile")]
        let overlay_started = std::time::Instant::now();
        if let Some(rectangle) = rectangle {
            if reuse_overlay {
                write_frame(
                    &mut remote.link,
                    FrameHeader {
                        kind: FrameKind::OverlayReuse,
                        flags: FLAG_END,
                        id,
                        payload_len: 4,
                    },
                    &remote.overlay_reference_id.to_le_bytes(),
                )?;
                remote.overlay_reference_id = id;
                remote.overlay_generation = overlay_generation;
                #[cfg(feature = "playback-profile")]
                if id <= 40 || id.is_multiple_of(30) {
                    log::debug!(
                        "playback_profile overlay_reuse bytes={}",
                        rectangle.byte_len()
                    );
                }
            } else {
                let row_bytes = usize::from(rectangle.width) * 4;
                let stride = usize::from(layout.visible_width) * 4;
                let total = rectangle.byte_len();
                let mut payload = vec![0; MAX_MMC_DATA_BYTES + 4];
                #[cfg(feature = "playback-profile")]
                let mut overlay_wire = 0_usize;
                let mut offset = 0;
                while offset < total {
                    let count = (total - offset).min(MAX_MMC_DATA_BYTES);
                    payload[..4].copy_from_slice(&(offset as u32).to_le_bytes());
                    let mut copied = 0;
                    while copied < count {
                        let position = offset + copied;
                        let column = position % row_bytes;
                        let length = (row_bytes - column).min(count - copied);
                        let source = (usize::from(rectangle.y) + position / row_bytes) * stride
                            + usize::from(rectangle.x) * 4
                            + column;
                        payload[4 + copied..4 + copied + length]
                            .copy_from_slice(&overlay[source..source + length]);
                        copied += length;
                    }
                    write_frame(
                        &mut remote.link,
                        FrameHeader {
                            kind: FrameKind::OverlayData,
                            flags: if offset + count == total { FLAG_END } else { 0 },
                            id,
                            payload_len: (count + 4) as u32,
                        },
                        &payload[..count + 4],
                    )?;
                    #[cfg(feature = "playback-profile")]
                    {
                        overlay_wire += count + 4;
                    }
                    offset += count;
                }
                #[cfg(feature = "playback-profile")]
                if id <= 40 || id.is_multiple_of(30) {
                    log::debug!(
                        "playback_profile overlay_wire raw={} wire={}",
                        total,
                        overlay_wire
                    );
                }
                remote.overlay_rectangle = Some(rectangle);
                remote.overlay_reference_id = id;
                remote.overlay_generation = overlay_generation;
            }
        } else {
            remote.overlay_rectangle = None;
            remote.overlay_reference_id = 0;
            remote.overlay_generation = None;
        }
        #[cfg(feature = "playback-profile")]
        if id <= 40 || id.is_multiple_of(30) {
            log::debug!(
                "playback_profile video_overlay bytes={} overlay_us={} total_us={}",
                overlay_bytes,
                overlay_started.elapsed().as_micros(),
                frame_started.elapsed().as_micros()
            );
        }
        self.video_credit -= 1;
        Ok(())
    }

    fn wait_for_credit(&mut self, stream: CreditStream, required: u32) -> Result<(), RemoteError> {
        loop {
            self.check_selection()?;
            let available = match stream {
                CreditStream::Audio => self.audio_credit,
                CreditStream::Video => self.video_credit,
            };
            if available >= required {
                return Ok(());
            }
            self.receive_async()?;
        }
    }

    fn receive_async(&mut self) -> Result<(), RemoteError> {
        let frame = read_frame(&mut self.link)?;
        if self.accept_async(&frame)? {
            return self.check_selection();
        }
        if frame.header.kind == FrameKind::Error {
            return Err(remote_host_error(&frame.payload)?);
        }
        Err(RemoteError::InvalidState(
            "unexpected host frame while awaiting credit",
        ))
    }

    fn finish(&mut self) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        while self.control.paused() {
            self.receive_async()?;
        }
        let payload = EndStream {
            epoch: self.audio_epoch.or(self.video_epoch).unwrap_or(0),
            reason: EndReason::Complete,
        }
        .encode();
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::EndStream,
                flags: FLAG_END,
                id: 0,
                payload_len: u32::try_from(payload.len())
                    .map_err(|_| RemoteError::InvalidState("end payload overflow"))?,
            },
            &payload,
        )
    }

    fn report_selection(&mut self, id: u32, applied: bool) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        let result = self
            .control
            .result(applied)
            .map_err(|_| RemoteError::InvalidState("selection before output ready"))?;
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::SelectionResult,
                flags: FLAG_END,
                id,
                payload_len: SelectionResult::LEN as u32,
            },
            &result.encode(),
        )
    }

    fn report_audio(&mut self, token: u32, applied: bool) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        let result = self
            .control
            .audio_result(applied)
            .map_err(|_| RemoteError::InvalidState("audio selection before ready"))?;
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::AudioSelectionResult,
                flags: FLAG_END,
                id: token,
                payload_len: AudioSelectionResult::LEN as u32,
            },
            &result.encode(),
        )
    }

    fn report_subtitle(&mut self, token: u32, applied: bool) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        let result = self
            .control
            .subtitle_result(applied)
            .map_err(|_| RemoteError::InvalidState("subtitle selection before ready"))?;
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::SubtitleSelectionResult,
                flags: FLAG_END,
                id: token,
                payload_len: SubtitleSelectionResult::LEN as u32,
            },
            &result.encode(),
        )
    }

    fn report_pause(&mut self, token: u32) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        let payload = PauseState {
            epoch: self
                .video_epoch
                .ok_or(RemoteError::InvalidState("pause before video"))?,
            paused: self.control.paused(),
        }
        .encode();
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::PauseState,
                flags: FLAG_END,
                id: token,
                payload_len: 8,
            },
            &payload,
        )
    }

    fn report_overlay(&mut self, token: u32) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        let state = OverlayState {
            epoch: self
                .control
                .result(true)
                .map_err(|_| RemoteError::InvalidState("overlay state before ready"))?
                .epoch,
            captions: self.control.caption_channel(),
            subtitles: self.control.subtitles_enabled(),
        };
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::OverlayState,
                flags: FLAG_END,
                id: token,
                payload_len: OverlayState::LEN as u32,
            },
            &state.encode(),
        )
    }

    fn accept_async(&mut self, frame: &IncomingFrame) -> Result<bool, RemoteError> {
        match frame.header.kind {
            FrameKind::NavInput if frame.header.flags == FLAG_END => {
                let input = dvd_p4_companion_protocol::NavInput::decode(&frame.payload)?;
                if !self.first_play
                    || !self.menu_input
                    || self.video_epoch != Some(input.epoch)
                    || frame.header.id <= self.last_control_id
                {
                    return Err(RemoteError::InvalidState("navigation input is not ready"));
                }
                self.last_control_id = frame.header.id;
                if self.control.paused() {
                    return Ok(true);
                }
                if input.action == dvd_p4_companion_protocol::NavAction::RootMenu {
                    if !self.root_menu_allowed.load(Ordering::Acquire) {
                        return Ok(true);
                    }
                    let mut queue = self.nav_input.lock().expect("navigation queue");
                    queue.clear();
                    queue.push_back(input);
                    self.menu_interrupt.store(true, Ordering::Release);
                    return Ok(true);
                }
                let mut queue = self.nav_input.lock().expect("navigation queue");
                if queue
                    .iter()
                    .any(|queued| queued.action == dvd_p4_companion_protocol::NavAction::RootMenu)
                {
                    return Ok(true);
                }
                if matches!(
                    input.action,
                    dvd_p4_companion_protocol::NavAction::Point {
                        activate: false,
                        ..
                    }
                ) && queue.back().is_some_and(|queued| {
                    matches!(
                        queued.action,
                        dvd_p4_companion_protocol::NavAction::Point {
                            activate: false,
                            ..
                        }
                    )
                }) {
                    queue.pop_back();
                }
                if queue.len() == 32 {
                    queue.pop_front();
                }
                queue.push_back(input);
                Ok(true)
            }
            FrameKind::SetOverlayState if frame.header.flags == FLAG_END => {
                let state = OverlayState::decode(&frame.payload)?;
                if frame.header.id <= self.last_control_id || self.video_epoch != Some(state.epoch)
                {
                    return Err(RemoteError::InvalidState(
                        "invalid overlay request epoch or identifier",
                    ));
                }
                // Both preference commands have the same ready/busy guard and
                // neither starts a restart. No other input runs between them.
                self.control
                    .request(frame.header.id, PlayerCommand::Captions(state.captions))
                    .map_err(|_| RemoteError::InvalidState("overlay request while not ready"))?;
                self.control
                    .request(frame.header.id, PlayerCommand::Subtitles(state.subtitles))
                    .map_err(|_| RemoteError::InvalidState("overlay request while not ready"))?;
                self.last_control_id = frame.header.id;
                self.report_overlay(frame.header.id)?;
                Ok(true)
            }
            FrameKind::SelectSubtitle if frame.header.flags == FLAG_END => {
                let selection = SubtitleSelection::decode(&frame.payload)?;
                if frame.header.id <= self.last_control_id {
                    return Err(RemoteError::InvalidState(
                        "subtitle request ID did not advance",
                    ));
                }
                self.last_control_id = frame.header.id;
                let outcome = self
                    .control
                    .request(frame.header.id, PlayerCommand::Subtitle(selection))
                    .map_err(|_| {
                        RemoteError::InvalidState("subtitle request before ready or while pending")
                    })?;
                if matches!(outcome, CommandOutcome::SubtitleRejected(_)) {
                    self.report_subtitle(frame.header.id, false)?;
                }
                Ok(true)
            }
            FrameKind::Seek if frame.header.flags == FLAG_END => {
                let position = SeekPosition::decode(&frame.payload)?;
                if frame.header.id <= self.last_control_id
                    || self.video_epoch != Some(position.epoch)
                {
                    return Err(RemoteError::InvalidState(
                        "invalid seek epoch or identifier",
                    ));
                }
                self.last_control_id = frame.header.id;
                self.control
                    .request(frame.header.id, PlayerCommand::Seek(position.tick_720khz))
                    .map_err(|_| RemoteError::InvalidState("seek before ready or while pending"))?;
                Ok(true)
            }
            FrameKind::SelectAudio if frame.header.flags == FLAG_END => {
                let selection = AudioSelection::decode(&frame.payload)?;
                if frame.header.id <= self.last_control_id {
                    return Err(RemoteError::InvalidState(
                        "audio request ID did not advance",
                    ));
                }
                self.last_control_id = frame.header.id;
                let outcome = self
                    .control
                    .request(frame.header.id, PlayerCommand::Audio(selection))
                    .map_err(|_| {
                        RemoteError::InvalidState("audio request before ready or while pending")
                    })?;
                if matches!(outcome, CommandOutcome::AudioRejected(_)) {
                    self.report_audio(frame.header.id, false)?;
                }
                Ok(true)
            }
            FrameKind::SetPaused if frame.header.flags == FLAG_END => {
                let pause = PauseState::decode(&frame.payload)?;
                if frame.header.id <= self.last_control_id || self.video_epoch != Some(pause.epoch)
                {
                    return Err(RemoteError::InvalidState(
                        "invalid pause request epoch or identifier",
                    ));
                }
                self.last_control_id = frame.header.id;
                self.control
                    .request(frame.header.id, PlayerCommand::Pause(pause.paused))
                    .map_err(|_| RemoteError::InvalidState("pause request while not ready"))?;
                self.nav_paused.store(pause.paused, Ordering::Release);
                self.report_pause(frame.header.id)?;
                Ok(true)
            }
            FrameKind::SelectChapter if frame.header.flags == FLAG_END => {
                let selection = ChapterSelection::decode(&frame.payload)?;
                if frame.header.id <= self.last_control_id {
                    return Err(RemoteError::InvalidState(
                        "chapter request ID did not advance",
                    ));
                }
                self.last_control_id = frame.header.id;
                let outcome = self
                    .control
                    .request(frame.header.id, PlayerCommand::Chapter(selection))
                    .map_err(|_| {
                        RemoteError::InvalidState("chapter request before ready or while pending")
                    })?;
                if matches!(outcome, CommandOutcome::ChapterRejected(_)) {
                    self.report_selection(frame.header.id, false)?;
                }
                Ok(true)
            }
            FrameKind::Credit if frame.header.flags == FLAG_END && frame.header.id == 0 => {
                let credit = Credit::decode(&frame.payload)?;
                match credit.stream {
                    CreditStream::Audio => {
                        if !is_current_epoch(
                            self.audio_epoch,
                            credit.epoch,
                            "audio credit epoch mismatch",
                        )? {
                            return Ok(true);
                        }
                        self.audio_credit = self
                            .audio_credit
                            .checked_add(credit.units)
                            .ok_or(RemoteError::InvalidState("audio credit overflow"))?;
                    }
                    CreditStream::Video => {
                        if !is_current_epoch(
                            self.video_epoch,
                            credit.epoch,
                            "video credit epoch mismatch",
                        )? {
                            return Ok(true);
                        }
                        self.video_credit = self
                            .video_credit
                            .checked_add(credit.units)
                            .ok_or(RemoteError::InvalidState("video credit overflow"))?;
                    }
                }
                Ok(true)
            }
            FrameKind::OverlayRefresh if frame.header.flags == FLAG_END && frame.header.id == 0 => {
                if !self.overlay_reuse || frame.payload.len() != 4 {
                    return Err(RemoteError::InvalidState("invalid overlay refresh request"));
                }
                let epoch =
                    u32::from_le_bytes(frame.payload.as_slice().try_into().expect("four bytes"));
                if !is_current_epoch(self.video_epoch, epoch, "overlay refresh epoch mismatch")? {
                    return Ok(true);
                }
                self.overlay_refresh.store(true, Ordering::Release);
                Ok(true)
            }
            FrameKind::VideoClock if frame.header.flags == FLAG_END && frame.header.id == 0 => {
                let clock = dvd_p4_companion_protocol::PresentationClock::decode(&frame.payload)?;
                if !is_current_epoch(self.video_epoch, clock.epoch, "video clock epoch mismatch")? {
                    return Ok(true);
                }
                self.control
                    .observe_video_clock(clock)
                    .map_err(|_| RemoteError::InvalidState("invalid output video clock"))?;
                Ok(true)
            }
            FrameKind::Clock if frame.header.flags == FLAG_END && frame.header.id == 0 => {
                let clock = Clock::decode(&frame.payload)?;
                if !is_current_epoch(self.audio_epoch, clock.epoch, "clock epoch mismatch")? {
                    return Ok(true);
                }
                let old_underruns = AUDIO_UNDERRUNS.fetch_max(clock.underruns, Ordering::Relaxed);
                if clock.underruns > old_underruns
                    && (old_underruns == 0 || clock.underruns / 100 > old_underruns / 100)
                {
                    log::warn!("playback_proxy audio_underruns={}", clock.underruns);
                }
                self.control
                    .observe_output_clock(clock)
                    .map_err(|_| RemoteError::InvalidState("invalid output audio clock"))?;
                self.last_clock = Some(clock);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

impl<L: Read + Write> MmcTransport for RemotePorts<'_, L> {
    type Error = RemoteError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        let id = self.begin_mmc(request, data)?;
        self.finish_mmc(id, request, data)
    }
}

fn allocate_id(next: &mut u32) -> u32 {
    let id = *next;
    *next = next.wrapping_add(1);
    if *next == 0 {
        *next = 1;
    }
    id
}

fn send_visible_frame(
    link: &mut impl Write,
    id: u32,
    layout: FrameLayout,
    storage: &[u8],
    total: u32,
) -> Result<(), RemoteError> {
    if visible_frame_is_contiguous(layout, total) {
        let length = usize::try_from(total)
            .map_err(|_| RemoteError::InvalidState("visible frame length does not fit target"))?;
        let visible = storage
            .get(..length)
            .ok_or(RemoteError::InvalidState("visible frame exceeds storage"))?;
        let mut sent = 0_u32;
        for chunk in visible.chunks(MAX_MMC_DATA_BYTES) {
            send_contiguous_video_chunk(link, id, chunk, &mut sent, total)?;
        }
        return Ok(());
    }

    let planes = [
        (
            0,
            layout.y_stride,
            usize::from(layout.visible_width),
            usize::from(layout.visible_height),
        ),
        (
            layout.cb_offset,
            layout.chroma_stride,
            usize::from(layout.visible_chroma_width()),
            usize::from(layout.visible_chroma_height()),
        ),
        (
            layout.cr_offset,
            layout.chroma_stride,
            usize::from(layout.visible_chroma_width()),
            usize::from(layout.visible_chroma_height()),
        ),
    ];
    let mut payload = vec![0; MAX_FRAME_PAYLOAD as usize];
    let mut used = 0_usize;
    let mut sent = 0_u32;
    for (plane_offset, stride, width, height) in planes {
        for row in 0..height {
            let start = plane_offset
                .checked_add(
                    row.checked_mul(stride)
                        .ok_or(RemoteError::InvalidState("video row offset overflow"))?,
                )
                .ok_or(RemoteError::InvalidState("video row offset overflow"))?;
            let end = start
                .checked_add(width)
                .ok_or(RemoteError::InvalidState("video row length overflow"))?;
            let mut source = storage
                .get(start..end)
                .ok_or(RemoteError::InvalidState("video row outside frame storage"))?;
            while !source.is_empty() {
                let take = source.len().min(MAX_MMC_DATA_BYTES - used);
                payload[4 + used..4 + used + take].copy_from_slice(&source[..take]);
                used += take;
                source = &source[take..];
                if used == MAX_MMC_DATA_BYTES {
                    send_video_chunk(link, id, &mut payload, used, &mut sent, total)?;
                    used = 0;
                }
            }
        }
    }
    if used != 0 {
        send_video_chunk(link, id, &mut payload, used, &mut sent, total)?;
    }
    if sent != total {
        return Err(RemoteError::InvalidState(
            "packed video length disagrees with metadata",
        ));
    }
    Ok(())
}

fn visible_frame_is_contiguous(layout: FrameLayout, total: u32) -> bool {
    let width = usize::from(layout.visible_width);
    let height = usize::from(layout.visible_height);
    let chroma_width = usize::from(layout.visible_chroma_width());
    let chroma_height = usize::from(layout.visible_chroma_height());
    let y_len = width.checked_mul(height);
    let chroma_len = chroma_width.checked_mul(chroma_height);
    layout.visible_width == layout.coded_width
        && layout.visible_height == layout.coded_height
        && layout.y_stride == width
        && layout.chroma_stride == chroma_width
        && y_len == Some(layout.cb_offset)
        && y_len
            .zip(chroma_len)
            .and_then(|(y, chroma)| y.checked_add(chroma))
            == Some(layout.cr_offset)
        && usize::try_from(total).ok() == Some(layout.allocation_len())
}

fn send_contiguous_video_chunk(
    link: &mut impl Write,
    id: u32,
    data: &[u8],
    sent: &mut u32,
    total: u32,
) -> Result<(), RemoteError> {
    let data_len = u32::try_from(data.len())
        .map_err(|_| RemoteError::InvalidState("video chunk length overflow"))?;
    let next = sent
        .checked_add(data_len)
        .ok_or(RemoteError::InvalidState("video data offset overflow"))?;
    if next > total {
        return Err(RemoteError::InvalidState("video data exceeds metadata"));
    }
    let payload_len = data_len
        .checked_add(4)
        .ok_or(RemoteError::InvalidState("video payload length overflow"))?;
    let header = FrameHeader {
        kind: FrameKind::VideoData,
        flags: if next == total { FLAG_END } else { 0 },
        id,
        payload_len,
    };
    let mut prefix = [0_u8; HEADER_LEN + 4];
    prefix[..HEADER_LEN].copy_from_slice(&header.encode());
    prefix[HEADER_LEN..].copy_from_slice(&sent.to_le_bytes());
    link.write_all(&prefix)?;
    link.write_all(data)?;
    link.flush()?;
    *sent = next;
    Ok(())
}

fn send_video_chunk(
    link: &mut impl Write,
    id: u32,
    payload: &mut [u8],
    data_len: usize,
    sent: &mut u32,
    total: u32,
) -> Result<(), RemoteError> {
    payload[..4].copy_from_slice(&sent.to_le_bytes());
    let data_len = u32::try_from(data_len)
        .map_err(|_| RemoteError::InvalidState("video chunk length overflow"))?;
    let next = sent
        .checked_add(data_len)
        .ok_or(RemoteError::InvalidState("video data offset overflow"))?;
    if next > total {
        return Err(RemoteError::InvalidState("video data exceeds metadata"));
    }
    let payload_len = usize::try_from(data_len)
        .ok()
        .and_then(|length| length.checked_add(4))
        .ok_or(RemoteError::InvalidState("video payload length overflow"))?;
    write_frame(
        link,
        FrameHeader {
            kind: FrameKind::VideoData,
            flags: if next == total { FLAG_END } else { 0 },
            id,
            payload_len: u32::try_from(payload_len)
                .map_err(|_| RemoteError::InvalidState("video payload length overflow"))?,
        },
        &payload[..payload_len],
    )?;
    *sent = next;
    Ok(())
}

struct IncomingFrame {
    header: FrameHeader,
    payload: Vec<u8>,
}

fn read_frame(link: &mut impl Read) -> Result<IncomingFrame, RemoteError> {
    let header = read_frame_header(link)?;
    read_frame_payload(link, header)
}

fn read_frame_header(link: &mut impl Read) -> Result<FrameHeader, RemoteError> {
    let mut header_bytes = [0; HEADER_LEN];
    link.read_exact(&mut header_bytes)?;
    FrameHeader::decode(&header_bytes)
        .inspect_err(|error| {
            log::warn!("playback_proxy bad_header error={error:?} bytes={header_bytes:02x?}");
        })
        .map_err(Into::into)
}

fn read_frame_payload(
    link: &mut impl Read,
    header: FrameHeader,
) -> Result<IncomingFrame, RemoteError> {
    let payload_len = usize::try_from(header.payload_len)
        .map_err(|_| RemoteError::InvalidState("payload length does not fit target"))?;
    let mut payload = vec![0; payload_len];
    link.read_exact(&mut payload)?;
    Ok(IncomingFrame { header, payload })
}

/// FreeRTOS ticks (100 Hz) allowed for a failure report to reach the host
/// before the TX FIFO is cleared.
const FAILURE_REPORT_DRAIN_TICKS: u32 = 50;
/// Longest diagnostic sent with a failure report.
const FAILURE_REPORT_DIAGNOSTIC_BYTES: usize = 200;

/// Tells the host why the session ended so it exits at once instead of
/// waiting for frames that never come. Best effort: the link itself may be
/// what failed, and a host that already reported an error is not answered.
fn report_failure(mut link: UsbCdc, failure: &SessionFailure) {
    let code = match failure {
        SessionFailure::Link(RemoteError::Io(_) | RemoteError::Peer(_)) => return,
        SessionFailure::Link(RemoteError::Malformed(_)) => ErrorCode::Malformed,
        SessionFailure::Link(RemoteError::SelectionChanged) => return,
        SessionFailure::Link(RemoteError::InvalidState(_)) => ErrorCode::InvalidState,
        SessionFailure::Selection(_) => ErrorCode::UnsupportedCapability,
        SessionFailure::Media(_) | SessionFailure::Stream(_) => ErrorCode::LocalIo,
    };
    let diagnostic = failure.to_string();
    let mut end = diagnostic.len().min(FAILURE_REPORT_DIAGNOSTIC_BYTES);
    while !diagnostic.is_char_boundary(end) {
        end -= 1;
    }
    let mut payload = [0_u8; ERROR_PREFIX_LEN + FAILURE_REPORT_DIAGNOSTIC_BYTES];
    let Ok(length) = encode_error(code, &diagnostic[..end], &mut payload) else {
        return;
    };
    let Ok(payload_len) = u32::try_from(length) else {
        return;
    };
    let header = FrameHeader {
        kind: FrameKind::Error,
        flags: FLAG_END,
        id: 0,
        payload_len,
    };
    if write_frame(&mut link, header, &payload[..length]).is_ok() {
        link.drain_output(FAILURE_REPORT_DRAIN_TICKS);
    }
}

/// Whether a host message for `epoch` belongs to the current epoch (`true`),
/// was already in flight when the P4 advanced past it (`false`), or names an
/// epoch the host cannot know yet.
fn is_current_epoch(
    current: Option<u32>,
    epoch: u32,
    mismatch: &'static str,
) -> Result<bool, RemoteError> {
    match current {
        Some(current) if epoch == current => Ok(true),
        Some(current) if epoch < current => Ok(false),
        _ => Err(RemoteError::InvalidState(mismatch)),
    }
}

fn write_frame(
    link: &mut impl Write,
    header: FrameHeader,
    payload: &[u8],
) -> Result<(), RemoteError> {
    if usize::try_from(header.payload_len).ok() != Some(payload.len())
        || payload.len() > MAX_FRAME_PAYLOAD as usize
    {
        return Err(RemoteError::InvalidState("outgoing frame length mismatch"));
    }
    let header = header.encode();
    link.write_all(&header)?;
    link.write_all(payload)?;
    link.flush()?;
    Ok(())
}

fn send_data(link: &mut impl Write, id: u32, data: &[u8]) -> Result<(), RemoteError> {
    for (index, chunk) in data.chunks(MAX_MMC_DATA_BYTES).enumerate() {
        let offset = index
            .checked_mul(MAX_MMC_DATA_BYTES)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(RemoteError::InvalidState("MMC data offset overflow"))?;
        let mut payload = vec![0; chunk.len() + 4];
        let payload_len = encode_mmc_data(offset, chunk, &mut payload)
            .map_err(|_| RemoteError::InvalidState("MMC data buffer is too short"))?;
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
                    .map_err(|_| RemoteError::InvalidState("MMC data payload overflow"))?,
            },
            &payload[..payload_len],
        )?;
    }
    Ok(())
}

fn remote_host_error(payload: &[u8]) -> Result<RemoteError, RemoteError> {
    let (code, diagnostic) = decode_error(payload)?;
    Ok(RemoteError::Peer(format!(
        "{code:?}: {}",
        String::from_utf8_lossy(diagnostic)
    )))
}

impl<L: Read + Write> DriveBackend for RemotePorts<'_, L> {
    fn begin_mmc(&mut self, request: MmcRequest, data: &[u8]) -> Result<u32, RemoteError> {
        Self::begin_mmc(self, request, data)
    }
    fn finish_mmc(
        &mut self,
        token: u32,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, RemoteError> {
        Self::finish_mmc(self, token, request, data)
    }
}
impl<L: Read + Write> OutputBackend for RemotePorts<'_, L> {
    fn supports_surround(&self, sample_rate: u32, bits: u8) -> bool {
        self.remote.surround_formats & Capabilities::surround_format_bit(sample_rate, bits) != 0
    }
    fn finish_audio(
        &mut self,
        end: dvd_p4_player_core::presentation::AudioEnd,
    ) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::AudioEnd,
                flags: FLAG_END,
                id: 0,
                payload_len: 12,
            },
            &end.encode(),
        )
    }
    fn configure_silent(&mut self, epoch: u32) -> Result<(), RemoteError> {
        self.wait_video_sender()?;
        if self.audio_epoch.is_some_and(|previous| epoch <= previous) {
            return Err(RemoteError::InvalidState("audio epoch did not advance"));
        }
        let payload = dvd_p4_companion_protocol::AudioSetup::Silent { epoch }.encode();
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::AudioConfig,
                flags: FLAG_END,
                id: 0,
                payload_len: 12,
            },
            &payload,
        )?;
        self.audio_epoch = Some(epoch);
        self.audio_config = None;
        self.audio_credit = 0;
        self.next_audio_id = 1;
        self.last_clock = None;
        Ok(())
    }
    fn configure_audio(&mut self, config: AudioConfig) -> Result<(), RemoteError> {
        Self::configure_audio(self, config)
    }
    fn configure_video(&mut self, config: VideoConfig) -> Result<(), RemoteError> {
        Self::configure_video(self, config)
    }
    fn send_audio(&mut self, pts: u64, first: u64, samples: &[u8]) -> Result<(), RemoteError> {
        Self::send_audio(self, pts, first, samples)
    }
    fn send_video(
        &mut self,
        frame: VideoFrame,
        layout: FrameLayout,
        storage: &[u8],
        captions: Option<&[dvd_p4_cea608::Screen; 4]>,
        overlay: &[u8],
        overlay_generation: Option<u64>,
    ) -> Result<(), RemoteError> {
        Self::send_video(
            self,
            frame,
            layout,
            storage,
            captions,
            overlay,
            overlay_generation,
        )
    }
    fn queue_video(&mut self, metadata: VideoFrame, frame: FrameToSend) -> Result<(), RemoteError> {
        if self.video_sender.is_none() {
            return Self::send_video(
                self,
                metadata,
                frame.layout,
                frame.pooled.as_ref(),
                frame.captions.as_deref(),
                frame
                    .overlay
                    .as_deref()
                    .map_or(&[], |pixels| pixels.as_ref()),
                frame.overlay_generation,
            );
        }
        self.wait_video_sender()?;
        if self.video_epoch != Some(metadata.epoch) {
            return Err(RemoteError::InvalidState("video frame epoch mismatch"));
        }
        self.wait_for_credit(CreditStream::Video, 1)?;
        self.video_credit -= 1;
        self.video_sender
            .as_mut()
            .expect("checked video sender")
            .submit(VideoSendJob { metadata, frame })
    }
    fn audio_capacity(&self) -> u32 {
        self.audio_credit
    }
    fn audio_buffered_frames(&self) -> Option<u32> {
        self.last_clock.map(|clock| clock.queued_frames)
    }
    fn video_capacity(&self) -> u32 {
        self.video_credit
    }
    fn video_writer_idle(&self) -> bool {
        self.video_sender
            .as_ref()
            .is_none_or(|sender| !sender.pending && !sender.audio_pending)
    }
    fn poll_video_writer(&mut self) -> Result<bool, RemoteError> {
        self.video_sender
            .as_mut()
            .map_or(Ok(true), VideoSender::poll)
    }
    fn audio_packet_frames(&self) -> usize {
        let bytes = self
            .remote
            .audio_config
            .map_or(4, |config| config.bytes_per_frame());
        (MAX_FRAME_PAYLOAD as usize - dvd_p4_companion_protocol::AUDIO_DATA_PREFIX_LEN) / bytes
    }
    fn finish(&mut self) -> Result<(), RemoteError> {
        Self::finish(self)
    }
}

#[cfg(test)]
#[path = "playback_proxy_tests.rs"]
mod tests;

impl<L: Read + Write> ControlBackend for RemotePorts<'_, L> {
    fn control(&self) -> &PlaybackControl {
        self.control
    }
    fn control_mut(&mut self) -> &mut PlaybackControl {
        self.control
    }
    fn receive_async(&mut self) -> Result<(), RemoteError> {
        Self::receive_async(self)
    }
    fn set_root_menu_allowed(&mut self, allowed: bool) {
        self.root_menu_allowed.store(allowed, Ordering::Release);
    }
    fn take_nav_input(&mut self) -> Option<dvd_p4_companion_protocol::NavInput> {
        let input = self.nav_input.lock().expect("navigation queue").pop_front();
        if input.is_some_and(|input| input.action == dvd_p4_companion_protocol::NavAction::RootMenu)
        {
            self.menu_interrupt.store(false, Ordering::Release);
        }
        input
    }
    fn menu_interrupt_requested(&self) -> bool {
        self.menu_interrupt.load(Ordering::Acquire)
    }
    fn menu_state(
        &mut self,
        state: dvd_p4_companion_protocol::MenuState,
    ) -> Result<(), RemoteError> {
        if !self.menu_input {
            return Ok(());
        }
        self.wait_video_sender()?;
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::MenuState,
                flags: FLAG_END,
                id: 0,
                payload_len: dvd_p4_companion_protocol::MenuState::LEN as u32,
            },
            &state.encode(),
        )
    }
    fn menu_overlay(
        &mut self,
        size: (u16, u16),
        pixels: &[u8],
        forced: bool,
    ) -> Result<(), RemoteError> {
        if !self.menu_input {
            return Ok(());
        }
        use dvd_p4_companion_protocol::overlay::OverlayRect;
        self.wait_video_sender()?;
        let epoch = self
            .video_epoch
            .ok_or(RemoteError::InvalidState("menu overlay before video"))?;
        let rectangle = if pixels.is_empty() {
            None
        } else {
            OverlayRect::bounds(pixels, size.0, size.1)?
        };
        let mut prefix = [0_u8; 20];
        prefix[..4].copy_from_slice(&epoch.to_le_bytes());
        if let Some(rectangle) = rectangle {
            prefix[4..12].copy_from_slice(&rectangle.encode());
        }
        prefix[16] = u8::from(forced);
        let Some(rectangle) = rectangle else {
            return write_frame(
                &mut self.link,
                FrameHeader {
                    kind: FrameKind::MenuOverlay,
                    flags: FLAG_END,
                    id: 0,
                    payload_len: 20,
                },
                &prefix,
            );
        };
        let total = rectangle.byte_len();
        let mut offset = 0_usize;
        let mut payload = Vec::with_capacity(MAX_FRAME_PAYLOAD as usize);
        while offset < total {
            payload.clear();
            prefix[12..16].copy_from_slice(
                &u32::try_from(offset)
                    .map_err(|_| RemoteError::InvalidState("menu overlay offset"))?
                    .to_le_bytes(),
            );
            payload.extend_from_slice(&prefix);
            let chunk_end = (offset + MAX_FRAME_PAYLOAD as usize - prefix.len()).min(total);
            while offset < chunk_end {
                let row = offset / (usize::from(rectangle.width) * 4);
                let column = offset % (usize::from(rectangle.width) * 4);
                let available = (usize::from(rectangle.width) * 4 - column).min(chunk_end - offset);
                let source = (usize::from(rectangle.y) + row) * usize::from(size.0) * 4
                    + usize::from(rectangle.x) * 4
                    + column;
                payload.extend_from_slice(&pixels[source..source + available]);
                offset += available;
            }
            write_frame(
                &mut self.link,
                FrameHeader {
                    kind: FrameKind::MenuOverlay,
                    flags: if offset == total { FLAG_END } else { 0 },
                    id: 0,
                    payload_len: u32::try_from(payload.len())
                        .map_err(|_| RemoteError::InvalidState("menu overlay length"))?,
                },
                &payload,
            )?;
        }
        Ok(())
    }
    fn report_selection(&mut self, token: u32, applied: bool) -> Result<(), RemoteError> {
        let kind = self.control.take_restart_kind();
        Self::report_selection(
            self,
            if kind == RestartKind::Chapter {
                token
            } else {
                0
            },
            applied,
        )?;
        self.report_audio(if kind == RestartKind::Audio { token } else { 0 }, applied)?;
        self.report_subtitle(
            if kind == RestartKind::Subtitle {
                token
            } else {
                0
            },
            applied,
        )?;
        self.report_pause(0)?;
        self.report_overlay(0)?;
        if kind == RestartKind::Seek {
            let position = SeekPosition {
                epoch: self
                    .control
                    .result(true)
                    .map_err(|_| RemoteError::InvalidState("seek before output ready"))?
                    .epoch,
                tick_720khz: self
                    .control
                    .resume_tick()
                    .ok_or(RemoteError::InvalidState("seek target absent"))?,
            };
            write_frame(
                &mut self.link,
                FrameHeader {
                    kind: FrameKind::SeekResult,
                    flags: FLAG_END,
                    id: token,
                    payload_len: SeekPosition::LEN as u32,
                },
                &position.encode(),
            )?;
        }
        Ok(())
    }
}
