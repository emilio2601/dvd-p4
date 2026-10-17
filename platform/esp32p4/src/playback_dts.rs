//! DTS Core packet assembly and PCM delivery on the P4 link task.

use super::{
    AUDIO_PACKET_BUFFER_COUNT, AudioToSend, AvState, BackendError, LinkReport, PlaybackBackend,
    SessionFailure, finish_link_audio, send_lpcm_audio, trim_audio,
};
use crate::psram::{PsramArray, PsramBuffer, PsramDtsCoded, PsramDtsSynthesis, PsramF32Buffer};
use dvd_p4_dts::{
    DvdFrameAssembler, MAX_FRAME_LEN, MAX_PRIMARY_CHANNELS, MAX_SAMPLES_PER_FRAME, PacketError,
    PredictionState,
};
use dvd_p4_playback::audio::{
    DtsDecodeProfile, DtsDecodeStorage, DtsPacketStream, decode_dts_frame,
};
use std::{io, ops::DerefMut, time::Instant};

const PRIMARY_SAMPLES: usize = MAX_PRIMARY_CHANNELS * 1024;

struct DtsRuntime {
    packets: DtsPacketStream<PsramBuffer>,
    synth: PsramDtsSynthesis,
    prediction: PsramArray<PredictionState>,
    coded: PsramDtsCoded,
    subbands: PsramArray<[[f32; 32]; 32]>,
    primary: PsramF32Buffer,
    lfe: PsramF32Buffer,
    pcm: PsramBuffer,
    channels: u8,
    output_channels: u8,
}

impl DtsRuntime {
    #[inline(never)]
    fn try_new(stream: u8, channels: u8, output_channels: u8) -> Result<Self, SessionFailure> {
        let encoded = PsramBuffer::try_allocate(MAX_FRAME_LEN)
            .map_err(|error| SessionFailure::Media(format!("DTS encoded frame: {error}")))?;
        let assembler = DvdFrameAssembler::with_storage(stream, encoded)
            .map_err(|error| SessionFailure::Selection(format!("DTS substream: {error:?}")))?;
        let mut prediction = PsramArray::try_allocate(1)
            .map_err(|error| SessionFailure::Media(format!("DTS predictor: {error}")))?;
        prediction
            .push(PredictionState::new())
            .map_err(|_| SessionFailure::Media("DTS predictor slot".into()))?;
        let mut subbands = PsramArray::try_allocate(MAX_PRIMARY_CHANNELS)
            .map_err(|error| SessionFailure::Media(format!("DTS subbands: {error}")))?;
        for _ in 0..MAX_PRIMARY_CHANNELS {
            subbands
                .push([[0.0; 32]; 32])
                .map_err(|_| SessionFailure::Media("DTS subband slot".into()))?;
        }
        Ok(Self {
            packets: DtsPacketStream::with_assembler(assembler),
            synth: PsramDtsSynthesis::try_allocate()
                .map_err(|error| SessionFailure::Media(format!("DTS synthesis: {error}")))?,
            prediction,
            coded: PsramDtsCoded::try_allocate()
                .map_err(|error| SessionFailure::Media(format!("DTS coded samples: {error}")))?,
            subbands,
            primary: PsramF32Buffer::try_allocate(PRIMARY_SAMPLES)
                .map_err(|error| SessionFailure::Media(format!("DTS primary PCM: {error}")))?,
            lfe: PsramF32Buffer::try_allocate(1024)
                .map_err(|error| SessionFailure::Media(format!("DTS LFE PCM: {error}")))?,
            pcm: PsramBuffer::try_allocate(
                MAX_SAMPLES_PER_FRAME * usize::from(output_channels) * 2,
            )
            .map_err(|error| SessionFailure::Media(format!("DTS output PCM: {error}")))?,
            channels,
            output_channels,
        })
    }

    fn reset(&mut self) {
        self.packets.reset();
        self.synth.reset();
        self.prediction.as_mut()[0].start_frame(false);
    }

    fn finish(&self) -> Result<(), SessionFailure> {
        self.packets
            .finish()
            .map_err(|error| SessionFailure::Media(format!("DVD DTS end: {error:?}")))
    }
}

pub(super) struct LinkDtsState {
    runtime: Option<DtsRuntime>,
    stream: u8,
    channels: u8,
    free: Vec<PsramBuffer>,
    pending: Vec<AudioToSend>,
    allocated: usize,
    resume_tick: Option<u64>,
    first_kept_sample: Option<u64>,
    end_seen: bool,
}

impl LinkDtsState {
    pub(super) fn new(stream: u8, channels: u8, resume_tick: Option<u64>) -> Self {
        Self {
            runtime: None,
            stream,
            channels,
            free: Vec::new(),
            pending: Vec::with_capacity(AUDIO_PACKET_BUFFER_COUNT),
            allocated: 0,
            resume_tick,
            first_kept_sample: None,
            end_seen: false,
        }
    }

    pub(super) fn reset(&mut self) {
        if let Some(runtime) = &mut self.runtime {
            runtime.reset();
        }
        self.first_kept_sample = None;
        self.end_seen = false;
        for audio in self.pending.drain(..) {
            self.free.push(audio.buffer);
        }
    }

    pub(super) fn push<B: PlaybackBackend>(
        &mut self,
        transport: &mut B,
        payload: &[u8],
        pts_90khz: Option<u64>,
        av: &mut AvState,
        report: &mut LinkReport,
    ) -> Result<(), SessionFailure> {
        let output_channels = if self.channels == 6 && transport.supports_surround(48_000, 16) {
            6
        } else {
            2
        };
        if self.runtime.is_none() {
            self.runtime = Some(DtsRuntime::try_new(
                self.stream,
                self.channels,
                output_channels,
            )?);
        }
        let runtime = self.runtime.as_mut().expect("DTS runtime initialized");
        let free = &mut self.free;
        let pending = &mut self.pending;
        let allocated = &mut self.allocated;
        let first_kept_sample = &mut self.first_kept_sample;
        let resume_tick = self.resume_tick;
        let mut delivery_error = None;
        let DtsRuntime {
            packets,
            synth,
            prediction,
            coded,
            subbands,
            primary,
            lfe,
            pcm,
            channels,
            output_channels,
        } = runtime;
        let result = packets.push_packet(payload, pts_90khz, |frame, start| {
            let delivery = (|| {
                let subbands: &mut [[[f32; 32]; 32]; MAX_PRIMARY_CHANNELS] = subbands
                    .as_mut()
                    .try_into()
                    .map_err(|_| SessionFailure::Media("DTS subband storage".into()))?;
                let mut storage = DtsDecodeStorage {
                    coded: coded.deref_mut(),
                    subbands,
                    primary: primary.as_mut(),
                    lfe: lfe.as_mut(),
                };
                let decode_started = Instant::now();
                let mut profile = DtsDecodeProfile::default();
                let frames = decode_dts_frame(
                    frame.bytes,
                    synth.deref_mut(),
                    &mut prediction.as_mut()[0],
                    &mut storage,
                    pcm.as_mut(),
                    *channels,
                    *output_channels,
                    &mut profile,
                )
                .map_err(|error| SessionFailure::Stream(format!("DVD DTS decode: {error}")))?;
                report.dts_core_frames = report.dts_core_frames.saturating_add(1);
                report.dts_decode_us = report.dts_decode_us.saturating_add(
                    u64::try_from(decode_started.elapsed().as_micros()).unwrap_or(u64::MAX),
                );
                report.dts_header_us = report.dts_header_us.saturating_add(profile.header_us);
                report.dts_parse_us = report.dts_parse_us.saturating_add(profile.parse_us);
                report.dts_dequantize_us = report
                    .dts_dequantize_us
                    .saturating_add(profile.dequantize_us);
                report.dts_reconstruction_us = report
                    .dts_reconstruction_us
                    .saturating_add(profile.reconstruction_us);
                report.dts_synthesis_us =
                    report.dts_synthesis_us.saturating_add(profile.synthesis_us);
                report.dts_mix_us = report.dts_mix_us.saturating_add(profile.mix_us);
                let frame_bytes = usize::from(*output_channels) * 2;
                let len = frames * frame_bytes;
                let mut buffer = if let Some(buffer) = free.pop() {
                    buffer
                } else if *allocated < AUDIO_PACKET_BUFFER_COUNT {
                    *allocated += 1;
                    PsramBuffer::try_allocate(MAX_SAMPLES_PER_FRAME * frame_bytes).map_err(
                        |error| SessionFailure::Media(format!("DTS packet buffer: {error}")),
                    )?
                } else {
                    return Err(SessionFailure::Media(
                        "DTS data preceded video format beyond the bounded packet pool".into(),
                    ));
                };
                buffer.as_mut()[..len].copy_from_slice(&pcm.as_ref()[..len]);
                let mut audio = AudioToSend {
                    buffer,
                    offset: 0,
                    len,
                    first_sample: start.first_sample,
                    first_timestamp_720khz: start.first_tick_720khz,
                    frame_bytes,
                    sample_rate_hz: 48_000,
                };
                if !trim_audio(&mut audio, resume_tick, first_kept_sample)? {
                    free.push(audio.buffer);
                    return Ok(frames);
                }
                if av.epoch == 0 {
                    pending.push(audio);
                } else {
                    let sent = send_lpcm_audio(transport, &audio, av.sample_base)?;
                    av.end_sample = audio
                        .first_sample
                        .checked_sub(av.sample_base)
                        .and_then(|first| first.checked_add(sent))
                        .ok_or(BackendError::InvalidState("final DTS sample overflow"))?;
                    report.audio_frames = report.audio_frames.saturating_add(sent);
                    free.push(audio.buffer);
                }
                Ok(frames)
            })();
            match delivery {
                Ok(samples) => Ok(samples),
                Err(error) => {
                    delivery_error = Some(error);
                    Err(io::Error::other("DTS output cancelled"))
                }
            }
        });
        if let Some(error) = delivery_error {
            return Err(error);
        }
        result.map_err(|error| match error {
            PacketError::Sink(error) => SessionFailure::Stream(format!("DVD DTS time: {error}")),
            other => SessionFailure::Stream(format!("DVD DTS packet: {other:?}")),
        })
    }

    pub(super) fn flush_pending<B: PlaybackBackend>(
        &mut self,
        transport: &mut B,
        av: &mut AvState,
        report: &mut LinkReport,
    ) -> Result<(), SessionFailure> {
        for audio in self.pending.drain(..) {
            let frames = send_lpcm_audio(transport, &audio, av.sample_base)?;
            av.end_sample = audio
                .first_sample
                .checked_sub(av.sample_base)
                .and_then(|first| first.checked_add(frames))
                .ok_or(BackendError::InvalidState("final DTS sample overflow"))?;
            report.audio_frames = report.audio_frames.saturating_add(frames);
            self.free.push(audio.buffer);
        }
        if self.end_seen {
            finish_link_audio(transport, av)?;
            self.end_seen = false;
        }
        Ok(())
    }

    pub(super) fn finish(&mut self) -> Result<(), SessionFailure> {
        self.runtime
            .as_ref()
            .ok_or_else(|| SessionFailure::Media("no selected DTS stream".into()))?
            .finish()?;
        self.end_seen = true;
        Ok(())
    }

    pub(super) fn clear_end(&mut self) {
        self.end_seen = false;
    }
}
