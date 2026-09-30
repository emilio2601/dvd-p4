//! USB companion adapter for the P4 playback engine.
use crate::playback_engine::BackendError as RemoteError;
use crate::{playback_engine::*, usb_cdc::UsbCdc};
use dvd_p4_companion_protocol::PayloadCodec;
use dvd_p4_companion_protocol::{
    AudioConfig, Capabilities, ChapterSelection, Clock, Credit, CreditStream, ERROR_PREFIX_LEN,
    EndReason, EndStream, ErrorCode, FLAG_END, FrameHeader, FrameKind, HEADER_LEN,
    MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES, MAX_MMC_TRANSFER, MmcWireError, ProtocolError,
    SelectionResult, VideoConfig, VideoFrame, WireMmcRequest, decode_error, decode_mmc_completion,
    decode_mmc_data, encode_audio_data, encode_error, encode_mmc_data,
};
use dvd_p4_mmc::{DataDirection, MmcCompletion, MmcRequest, MmcTransport};
use dvd_p4_mpeg2::FrameLayout;
use dvd_p4_player_core::control::{CommandOutcome, PlaybackControl, RestartKind};
use dvd_p4_player_core::presentation::{
    AudioSelection, AudioSelectionResult, OverlayState, PauseState, PlayerCommand, SeekPosition,
    SubtitleSelection, SubtitleSelectionResult,
};
use std::{
    io::{Read, Write},
    thread,
    time::Duration,
};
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
    let report = loop {
        log::info!("playback_proxy waiting_for_host interface=usb-otg-tinyusb-cdc");
        link.wait_connected();
        match link.discard_input() {
            Ok(discarded) => log::info!("playback_proxy link_ready discarded_bytes={discarded}"),
            Err(error) => {
                log::warn!("playback_proxy link_reset_failed error={error}");
                link.wait_session_end();
                continue;
            }
        }
        let mut transport = RemoteMmcTransport::new(link);
        let outcome = match transport.handshake() {
            Ok((control, first_play)) => {
                run_session(PlaybackSession::new(transport, control).with_first_play(first_play))
            }
            Err(error) => Err(SessionFailure::Link(error)),
        };
        match outcome {
            Ok(report) => break report,
            Err(error) => {
                log::warn!("playback_proxy session_lost error={error}");
                report_failure(link, &error);
                link.discard_output();
                link.wait_session_end();
            }
        }
    };
    log::info!(
        "playback_proxy AV_COMPLETE vob_files={} frames={} dropped_frames={} private_packets={} audio_frames={} status=complete",
        report.vob_files,
        report.frames,
        report.dropped_frames,
        report.private_packets,
        report.audio_frames
    );
    loop {
        thread::sleep(Duration::from_secs(60));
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
    next_mmc_id: u32,
    next_audio_id: u32,
    next_video_id: u32,
    last_clock: Option<Clock>,
    audio_credit: u32,
    video_credit: u32,
    audio_epoch: Option<u32>,
    video_epoch: Option<u32>,
    last_control_id: u32,
    first_play: bool,
    menu_button: Option<u8>,
}

impl<L: Read + Write> RemoteMmcTransport<L> {
    const fn new(link: L) -> Self {
        Self {
            link,
            next_mmc_id: 1,
            next_audio_id: 1,
            next_video_id: 1,
            last_clock: None,
            audio_credit: 0,
            video_credit: 0,
            audio_epoch: None,
            video_epoch: None,
            last_control_id: 0,
            first_play: false,
            menu_button: None,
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
                    | dvd_p4_companion_protocol::features::FIRST_PLAY,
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
        Ok((control, self.first_play))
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
    fn video_capacity(&self) -> u32 {
        self.video_credit
    }
    fn audio_packet_frames(&self) -> usize {
        (MAX_FRAME_PAYLOAD as usize - dvd_p4_companion_protocol::AUDIO_DATA_PREFIX_LEN) / 4
    }
    fn stall_millis(&self) -> u32 {
        UsbCdc::stall_millis()
    }
}
impl<L: Read + Write> RemotePorts<'_, L> {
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
        let payload = WireMmcRequest { lun: 0, request }.encode();
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::MmcRequest,
                flags: FLAG_END,
                id,
                payload_len: u32::try_from(payload.len())
                    .map_err(|_| RemoteError::InvalidState("request payload overflow"))?,
            },
            &payload,
        )?;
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
            let frame = read_frame(&mut self.link).inspect_err(|_| {
                log::warn!("playback_proxy mmc_receive_failed id={id} received={received} request={request:?}");
            })?;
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
                FrameKind::MmcData if request.direction == DataDirection::FromDrive => {
                    if saw_data_end {
                        return Err(RemoteError::InvalidState("MMC data arrived after END"));
                    }
                    let chunk = decode_mmc_data(&frame.payload)?;
                    if usize::try_from(chunk.offset).ok() != Some(received) {
                        return Err(RemoteError::InvalidState(
                            "MMC data offset is not contiguous",
                        ));
                    }
                    if chunk.data.is_empty() || chunk.data.len() > data.len() - received {
                        return Err(RemoteError::InvalidState("invalid MMC data chunk length"));
                    }
                    let next = received + chunk.data.len();
                    data[received..next].copy_from_slice(chunk.data);
                    received = next;
                    saw_data_end = frame.header.flags == FLAG_END;
                }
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
        let epoch = self
            .audio_epoch
            .ok_or(RemoteError::InvalidState("audio data before configuration"))?;
        let frames = u32::try_from(samples_le.len() / 4)
            .map_err(|_| RemoteError::InvalidState("audio packet is too large"))?;
        if !samples_le.len().is_multiple_of(4) || frames == 0 {
            return Err(RemoteError::InvalidState("invalid stereo audio byte count"));
        }
        #[cfg(feature = "playback-profile")]
        let credit_started = std::time::Instant::now();
        self.wait_for_credit(CreditStream::Audio, frames)?;
        #[cfg(feature = "playback-profile")]
        record_profile_elapsed(&AUDIO_CREDIT_WAIT_MICROS, credit_started);
        let mut payload = vec![0; MAX_FRAME_PAYLOAD as usize];
        let length = encode_audio_data(
            epoch,
            pts_90khz,
            first_sample,
            frames,
            samples_le,
            &mut payload,
        )?;
        let id = allocate_id(&mut self.next_audio_id);
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::AudioData,
                flags: FLAG_END,
                id,
                payload_len: u32::try_from(length)
                    .map_err(|_| RemoteError::InvalidState("audio payload overflow"))?,
            },
            &payload[..length],
        )?;
        self.audio_credit -= frames;
        Ok(())
    }

    fn configure_video(&mut self, config: VideoConfig) -> Result<(), RemoteError> {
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
        self.video_credit = 0;
        self.next_video_id = 1;
        Ok(())
    }

    fn send_video(
        &mut self,
        mut metadata: VideoFrame,
        layout: FrameLayout,
        storage: &[u8],
        captions: Option<&[dvd_p4_cea608::Screen; 4]>,
        overlay: &[u8],
    ) -> Result<(), RemoteError> {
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
        let prefix_len = VideoFrame::LEN + rectangle.map_or(0, |_| OverlayRect::LEN);
        let length = prefix_len
            + captions.map_or(0, |_| dvd_p4_companion_protocol::captions::SNAPSHOT_BYTES);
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
        drop(payload);
        send_visible_frame(&mut self.link, id, layout, storage, expected)?;
        if let Some(rectangle) = rectangle {
            let row_bytes = usize::from(rectangle.width) * 4;
            let stride = usize::from(layout.visible_width) * 4;
            let total = rectangle.byte_len();
            let mut payload = vec![0; MAX_MMC_DATA_BYTES + 4];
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
                    &mut self.link,
                    FrameHeader {
                        kind: FrameKind::OverlayData,
                        flags: if offset + count == total { FLAG_END } else { 0 },
                        id,
                        payload_len: (count + 4) as u32,
                    },
                    &payload[..count + 4],
                )?;
                offset += count;
            }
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
            FrameKind::ActivateMenuButton if frame.header.flags == FLAG_END => {
                let button = match frame.payload.as_slice() {
                    [button @ 0..=36] => *button,
                    _ => return Err(RemoteError::InvalidState("invalid menu button payload")),
                };
                if !self.first_play
                    || self.video_epoch.is_none()
                    || frame.header.id <= self.last_control_id
                    || self.menu_button.is_some()
                {
                    return Err(RemoteError::InvalidState("menu button is not ready"));
                }
                self.last_control_id = frame.header.id;
                self.menu_button = Some(button);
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
                if self.last_clock.is_none_or(|previous| {
                    let interval = u64::from(clock.sample_rate).saturating_mul(5);
                    previous.rendered_frames / interval != clock.rendered_frames / interval
                }) {
                    log::info!(
                        "playback_proxy audio_clock rendered_frames={} queued_frames={} underruns={}",
                        clock.rendered_frames,
                        clock.queued_frames,
                        clock.underruns
                    );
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
    let mut header_bytes = [0; HEADER_LEN];
    link.read_exact(&mut header_bytes)?;
    let header = FrameHeader::decode(&header_bytes).inspect_err(|error| {
        log::warn!("playback_proxy bad_header error={error:?} bytes={header_bytes:02x?}");
    })?;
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
    fn finish_audio(
        &mut self,
        end: dvd_p4_player_core::presentation::AudioEnd,
    ) -> Result<(), RemoteError> {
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
    ) -> Result<(), RemoteError> {
        Self::send_video(self, frame, layout, storage, captions, overlay)
    }
    fn audio_capacity(&self) -> u32 {
        self.audio_credit
    }
    fn video_capacity(&self) -> u32 {
        self.video_credit
    }
    fn audio_packet_frames(&self) -> usize {
        (MAX_FRAME_PAYLOAD as usize - dvd_p4_companion_protocol::AUDIO_DATA_PREFIX_LEN) / 4
    }
    fn finish(&mut self) -> Result<(), RemoteError> {
        Self::finish(self)
    }
    fn stall_millis(&self) -> u32 {
        UsbCdc::stall_millis()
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
    fn take_menu_button(&mut self) -> Option<u8> {
        self.menu_button.take()
    }
    fn menu_waiting(&mut self, count: u8, preferred: u8) -> Result<(), RemoteError> {
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::MenuWaiting,
                flags: FLAG_END,
                id: 0,
                payload_len: 2,
            },
            &[count, preferred],
        )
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
