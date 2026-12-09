//! Local ISO presentation. The P4 transport is not involved.
#[path = "dvd_budget.rs"]
mod budget;
#[path = "kiosk_child.rs"]
mod kiosk_child;
#[path = "dvd_menu_player.rs"]
mod menu;
use std::{
    collections::VecDeque,
    error::Error,
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::dvd_audio::AudioOutput;
use crate::dvd_navigation::{Navigator, Route};
use crate::dvd_overlay::{Assembly, Overlays};
use crate::dvd_source::DvdBlockDevice;
use dvd_p4_dvd_ifo::{AudioCodec, AudioStream};
use dvd_p4_dvd_menu::vm::Action;
use dvd_p4_host::{
    HostDecodedFrame,
    audio::{AudioSink, AudioSinkError, CpalAudioSink},
    video::GliumVideoSink,
    write_visible_frame,
};
use dvd_p4_mpeg2::VideoFormat;
use dvd_p4_playback::video_format;
use dvd_p4_player_core::control::{
    RestartTarget, plan_audio_restart, plan_chapter_restart, plan_time_restart,
};
use dvd_p4_player_core::presentation::{
    AudioConfig, AudioData, ChapterSelection, SampleFormat, VideoConfig, VideoFrame,
};
use dvd_p4_player_core::{AudioTimeline, PresentationPolicy, VideoDecision, VideoTimestamp};
use dvd_p4_udf::UdfReader;
use glium::{
    Surface,
    glutin::surface::WindowSurface,
    winit::{
        event::{ElementState, Event, WindowEvent},
        event_loop::{ControlFlow, EventLoop},
        keyboard::{Key, NamedKey},
    },
};

use crate::dvd_decode::{self, AudioTrack, Observer, Options};

const VIDEO_QUEUE: usize = 32;
const CHANNEL_CAPACITY: usize = 16;
const AUDIO_CAPACITY: u32 = 48_000;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn local_log(started: Instant, message: std::fmt::Arguments<'_>) {
    dvd_p4_host::diagnostics::log(format_args!(
        "local +{:.3}s {message}",
        started.elapsed().as_secs_f64()
    ));
}

fn log_selected_audio(started: Instant, stream: AudioStream, output_channels: u8) {
    let codec = match stream.codec {
        AudioCodec::Lpcm => "LPCM",
        AudioCodec::Ac3 => "AC-3",
        AudioCodec::Dts => "DTS",
        AudioCodec::Mp2 => "MP2",
    };
    if output_channels == 2 && stream.channels > 2 {
        local_log(
            started,
            format_args!(
                "audio selected codec={codec} source_channels={} output_channels=2 downmix=on",
                stream.channels
            ),
        );
    } else {
        local_log(
            started,
            format_args!(
                "audio selected codec={codec} source_channels={} output_channels={output_channels}",
                stream.channels
            ),
        );
    }
}

#[derive(Clone, Debug)]
struct Request {
    route: Option<Arc<Route>>,
    epoch: u32,
    chapter: u16,
    audio: u16,
    resume_tick: Option<u64>,
}

struct Control {
    epoch: AtomicU32,
    stopped: AtomicBool,
    request: Mutex<Option<Request>>,
    wake: Condvar,
}
impl Control {
    fn new(chapter: u16) -> Self {
        Self {
            epoch: AtomicU32::new(1),
            stopped: AtomicBool::new(false),
            request: Mutex::new(Some(Request {
                route: None,
                epoch: 1,
                chapter,
                audio: 0,
                resume_tick: None,
            })),
            wake: Condvar::new(),
        }
    }
    fn seek(&self, request: Request) {
        self.epoch.store(request.epoch, Ordering::Release);
        *self
            .request
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(request);
        self.wake.notify_one();
    }
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        // Hold the same mutex as the wait predicate to prevent a lost wake.
        let _guard = self
            .request
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.wake.notify_one();
    }
    fn current(&self, epoch: u32) -> bool {
        !self.stopped.load(Ordering::Acquire) && self.epoch.load(Ordering::Acquire) == epoch
    }
    fn next(&self) -> Option<Request> {
        let mut next = self
            .request
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if self.stopped.load(Ordering::Acquire) {
                return None;
            }
            if let Some(request) = next.take() {
                return Some(request);
            }
            next = self
                .wake
                .wait(next)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

struct Picture {
    captions: Box<[dvd_p4_cea608::Screen; 4]>,
    config: VideoConfig,
    frame: VideoFrame,
    cadence: dvd_p4_mpeg2::PresentationCadence,
    pixels: Vec<u8>,
    chapter: u16,
}

enum Media {
    SeekReady(u64),
    ClockSegment(dvd_decode::ClockSegment),
    Nav(Box<dvd_p4_dvd_menu::nav::Nav>),
    Spu(u64, Vec<u8>),
    Opened(u16),
    Tracks(Vec<AudioTrack>),
    Video(Picture),
    Audio {
        output: AudioOutput,
        samples: Vec<u8>,
    },
    AudioFinished(u64),
    Finished,
    Failed(String),
}
struct Envelope {
    epoch: u32,
    media: Media,
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "selection cancelled")
}
fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn send(
    control: &Control,
    channel: &mpsc::SyncSender<Envelope>,
    mut envelope: Envelope,
) -> io::Result<()> {
    loop {
        if !control.current(envelope.epoch) {
            return Err(cancelled());
        }
        match channel.try_send(envelope) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Full(returned)) => envelope = returned,
            Err(mpsc::TrySendError::Disconnected(_)) => return Err(cancelled()),
        }
        thread::sleep(Duration::from_millis(2));
    }
}

struct Output<'a> {
    started: Instant,
    captions: dvd_p4_cea608::Decoder,
    route: Option<Arc<Route>>,
    assembly: Assembly,
    epoch: u32,
    control: &'a Control,
    channel: &'a mpsc::SyncSender<Envelope>,
    format: Option<VideoFormat>,
    resume_tick: Option<u64>,
    audio_sample: u64,
    channels: u8,
    sample_rate_hz: u32,
    sample_bytes: usize,
    audio_track: u16,
}
impl Output<'_> {
    fn emit(&self, media: Media) -> io::Result<()> {
        send(
            self.control,
            self.channel,
            Envelope {
                epoch: self.epoch,
                media,
            },
        )
    }
}
impl Observer for Output<'_> {
    fn startup_stage(&mut self, stage: &'static str) {
        local_log(
            self.started,
            format_args!("decode {stage} epoch={}", self.epoch),
        );
    }
    fn seek_target(&self) -> Option<u64> {
        self.resume_tick
    }
    fn seek_ready(&mut self, tick: u64) -> io::Result<()> {
        self.resume_tick = Some(tick);
        self.emit(Media::SeekReady(tick))
    }
    fn clock_segment(&mut self, segment: dvd_decode::ClockSegment) -> io::Result<()> {
        // An incomplete SPU cannot cross a declared clock boundary.
        self.assembly.finish()?;
        self.assembly = Assembly::default();
        local_log(
            self.started,
            format_args!(
                "clock segment epoch={} sector={} output_start={} offset={}",
                self.epoch, segment.sector, segment.output_start, segment.offset
            ),
        );
        self.emit(Media::ClockSegment(segment))
    }
    fn reset_captions(&mut self) {
        self.captions = dvd_p4_cea608::Decoder::default();
    }
    fn captions(&mut self, fields: &[dvd_p4_cea608::Field]) {
        for field in fields {
            self.captions.push(usize::from(field.index), field.pair);
        }
    }
    fn nav(&mut self, nav: dvd_p4_dvd_menu::nav::Nav) -> io::Result<()> {
        self.emit(Media::Nav(Box::new(nav)))
    }
    fn subpicture(&mut self, pts: Option<u64>, payload: &[u8]) -> io::Result<()> {
        if self
            .route
            .as_ref()
            .and_then(|r| r.subpicture)
            .is_some_and(|id| payload.first() == Some(&(0x20 + id)))
        {
            let epoch = self.epoch;
            let control = self.control;
            let channel = self.channel;
            self.assembly.push(pts, &payload[1..], |time, bytes| {
                send(
                    control,
                    channel,
                    Envelope {
                        epoch,
                        media: Media::Spu(time, bytes),
                    },
                )
            })?;
        }
        Ok(())
    }
    fn audio_finished(&mut self) -> io::Result<()> {
        self.emit(Media::AudioFinished(self.audio_sample))
    }
    fn output_channels(&self) -> u8 {
        self.channels
    }
    fn tracks(&mut self, tracks: Vec<AudioTrack>) -> io::Result<()> {
        if let Some(stream) = tracks
            .iter()
            .find(|track| track.number == self.audio_track)
            .map(|track| track.stream)
            && let Some(format) = stream.lpcm
        {
            self.sample_rate_hz = format.sample_rate_hz;
            self.sample_bytes = if format.bits_per_sample == 16 { 2 } else { 3 };
        }
        self.emit(Media::Tracks(tracks))
    }
    fn poll(&mut self) -> io::Result<()> {
        if self.control.current(self.epoch) {
            Ok(())
        } else {
            Err(cancelled())
        }
    }
    fn opened(&mut self, chapters: u16) -> io::Result<()> {
        self.emit(Media::Opened(chapters))
    }
    fn format(&mut self, format: VideoFormat) -> io::Result<()> {
        if let Some(route) = &self.route {
            let actual = video_config(self.epoch, format)?;
            if route_aspect_differs(route.video, &actual)? {
                local_log(
                    self.started,
                    format_args!(
                        "IFO/MPEG display aspect disagree ifo={:?} mpeg={}:{}; using IFO",
                        route.video.aspect.ratio(),
                        actual.display_aspect_num,
                        actual.display_aspect_den
                    ),
                );
            }
        }
        self.format = Some(format);
        Ok(())
    }
    fn video(
        &mut self,
        frame: HostDecodedFrame,
        pts: VideoTimestamp,
        chapter: u16,
    ) -> io::Result<()> {
        if self
            .resume_tick
            .is_some_and(|tick| pts.pts_90khz.saturating_mul(8) < tick)
        {
            return Ok(());
        }
        let format = self.format.ok_or_else(|| invalid("frame before format"))?;
        let mut config = video_config(self.epoch, format)?;
        if let Some(route) = &self.route {
            (config.display_aspect_num, config.display_aspect_den) = route.video.aspect.ratio();
        }
        let mut pixels = Vec::with_capacity(
            usize::try_from(
                config
                    .frame_bytes()
                    .map_err(|e| invalid(format!("{e:?}")))?,
            )
            .map_err(invalid)?,
        );
        write_visible_frame(&mut pixels, frame.layout, frame.frame.as_ref())?;
        let picture_flags = video_format::picture_flags(&frame);
        let metadata = VideoFrame {
            epoch: self.epoch,
            pts_90khz: pts.pts_90khz,
            duration_90khz: pts.duration_90khz,
            data_len: u32::try_from(pixels.len()).map_err(invalid)?,
            picture_flags,
        };
        self.emit(Media::Video(Picture {
            captions: dvd_p4_playback::captions::snapshot(&self.captions)?,
            config,
            frame: metadata,
            cadence: frame.presentation.cadence,
            pixels,
            chapter,
        }))
    }
    fn audio(&mut self, mut output: AudioOutput, samples: &[u8]) -> io::Result<()> {
        let skip = dvd_p4_playback::preroll::audio_skip_rate(
            output.first_tick_720khz,
            output.sample_frames,
            self.resume_tick,
            self.sample_rate_hz,
        );
        if skip == output.sample_frames {
            return Ok(());
        }
        output.first_tick_720khz += skip as u64 * 720_000 / u64::from(self.sample_rate_hz);
        output.sample_frames -= skip;
        output.first_sample = self.audio_sample;
        self.audio_sample += output.sample_frames as u64;
        self.emit(Media::Audio {
            output,
            samples: samples[skip * usize::from(self.channels) * self.sample_bytes..].to_vec(),
        })
    }
}

// Keep the 48 kHz boundary assertion used by the local restart test.
#[cfg(test)]
fn resume_skip(output: AudioOutput, tick: Option<u64>) -> usize {
    dvd_p4_playback::preroll::audio_skip(output.first_tick_720khz, output.sample_frames, tick)
}

fn worker(
    mut options: Options,
    control: &Control,
    channel: &mpsc::SyncSender<Envelope>,
    worker_channels: &AtomicU8,
    started: Instant,
    mut initial_udf: Option<UdfReader<DvdBlockDevice>>,
    metadata: crate::dvd_metadata::Shared,
) {
    let mut cache = crate::dvd_seek::Cache::for_live_playback();
    cache.metadata = metadata;
    while let Some(request) = control.next() {
        let output_channels = worker_channels.load(Ordering::Acquire);
        options.chapter = request.chapter;
        if request.audio != 0 {
            options.audio = request.audio;
        }
        let mut output = Output {
            started,
            captions: dvd_p4_cea608::Decoder::default(),
            route: None,
            assembly: Assembly::default(),
            epoch: request.epoch,
            control,
            channel,
            format: None,
            resume_tick: request.resume_tick,
            audio_sample: 0,
            channels: output_channels,
            sample_rate_hz: request
                .route
                .as_ref()
                .and_then(|route| route.audio)
                .and_then(|stream| stream.lpcm)
                .map_or(48_000, |format| format.sample_rate_hz),
            sample_bytes: request
                .route
                .as_ref()
                .and_then(|route| route.audio)
                .and_then(|stream| stream.lpcm)
                .map_or(2, |format| if format.bits_per_sample == 16 { 2 } else { 3 }),
            audio_track: options.audio,
        };
        output.route.clone_from(&request.route);
        if let Some(stream) = request.route.as_ref().and_then(|route| route.audio) {
            log_selected_audio(started, stream, output_channels);
        }
        local_log(
            started,
            format_args!(
                "decode start epoch={} chapter={} route={}",
                request.epoch,
                request.chapter,
                if request.route.is_some() {
                    "navigation"
                } else {
                    "direct"
                }
            ),
        );
        let result = if let Some(route) = &request.route {
            let decoded = (|| {
                if initial_udf.is_none() {
                    initial_udf = Some(
                        UdfReader::mount(DvdBlockDevice::open(&options.source)?)
                            .map_err(|error| invalid(format!("UDF mount: {error:?}")))?,
                    );
                }
                output.startup_stage("source reused from navigation");
                dvd_decode::decode_route_cached_udf(
                    initial_udf.as_mut().expect("source installed"),
                    route,
                    &mut output,
                    &mut cache,
                )
            })();
            decoded.and_then(|()| output.assembly.finish().map_err(Into::into))
        } else {
            dvd_decode::decode_cached(&options, &mut output, false, &mut cache)
        };
        if control.current(request.epoch) {
            let media = match result {
                Ok(()) => Media::Finished,
                Err(error) => Media::Failed(error.to_string()),
            };
            let _ = output.emit(media);
        }
    }
}

fn source_audio_config(epoch: u32, selected: Option<AudioStream>) -> AudioConfig {
    let lpcm = selected.and_then(|stream| stream.lpcm);
    AudioConfig {
        epoch,
        sample_rate: lpcm.map_or(48_000, |format| format.sample_rate_hz),
        channels: if selected.is_some_and(|stream| stream.channels == 6) {
            6
        } else {
            2
        },
        format: if lpcm.is_some_and(|format| format.bits_per_sample != 16) {
            SampleFormat::Signed24LittleEndian
        } else {
            SampleFormat::Signed16LittleEndian
        },
    }
}

fn video_config(epoch: u32, format: VideoFormat) -> io::Result<VideoConfig> {
    video_format::video_config(epoch, format).map_err(invalid)
}

fn route_aspect_differs(
    expected: dvd_p4_dvd_ifo::VideoAttributes,
    actual: &VideoConfig,
) -> io::Result<bool> {
    if (actual.width, actual.height) != (expected.width, expected.height) {
        return Err(invalid("IFO/MPEG video sizes disagree"));
    }
    Ok((actual.display_aspect_num, actual.display_aspect_den) != expected.aspect.ratio())
}

/// All queued local media is owned by one discontinuity epoch.
struct Buffers {
    epoch: u32,
    video: VecDeque<Picture>,
    pending: Option<Envelope>,
    ended: bool,
    audio_ended: bool,
}
impl Buffers {
    fn new(epoch: u32) -> Self {
        Self {
            epoch,
            video: VecDeque::new(),
            pending: None,
            ended: false,
            audio_ended: false,
        }
    }
    fn reset(&mut self, epoch: u32) {
        *self = Self::new(epoch);
    }
    fn receive(&mut self, receiver: &mpsc::Receiver<Envelope>) -> io::Result<Option<Media>> {
        loop {
            let envelope = if let Some(envelope) = self.pending.take() {
                envelope
            } else {
                match receiver.try_recv() {
                    Ok(envelope) => envelope,
                    Err(mpsc::TryRecvError::Empty) => return Ok(None),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        return Err(invalid("decode worker disconnected"));
                    }
                }
            };
            if envelope.epoch == self.epoch {
                return Ok(Some(envelope.media));
            }
        }
    }
    fn defer(&mut self, media: Media) {
        self.pending = Some(Envelope {
            epoch: self.epoch,
            media,
        });
    }
}

#[allow(clippy::struct_excessive_bools)] // Independent decoder, output, and menu completion states.
struct Player {
    started: Instant,
    last_startup_log: Instant,
    first_video_received: bool,
    first_audio_received: bool,
    first_audio_rendered: bool,
    first_frame_presented: bool,
    first_chapter: u16,
    chapter_limit: Option<(u16, u16)>,
    paused_at: Option<Instant>,
    cc_channel: usize,
    cc_screens: Box<[dvd_p4_cea608::Screen; 4]>,
    cc_phase: bool,
    caption_painter: dvd_p4_host::video::CaptionPainter,
    navigation: Option<Navigator>,
    route: Option<Arc<Route>>,
    overlays: Overlays,
    subtitle_raster: dvd_p4_host::video::SubtitleRaster,
    handoff: dvd_p4_player_core::video_clock::Handoff,
    menu_timing: dvd_p4_player_core::menu_timing::MenuTiming,
    menu_number: dvd_p4_host::video::MenuNumberEntry,
    menu_time_origin: Instant,
    cursor: (f64, f64),
    framebuffer: (u32, u32),
    output_pixel_aspect: (u32, u32),
    buffers: Buffers,
    receiver: mpsc::Receiver<Envelope>,
    control: Arc<Control>,
    audio: CpalAudioSink,
    worker_channels: Arc<AtomicU8>,
    output_preference: dvd_p4_host::audio::OutputPreference,
    timeline: AudioTimeline,
    anchored: bool,
    video_prepared: bool,
    tracks: Vec<AudioTrack>,
    selected_audio: u16,
    clock_segments: Vec<dvd_decode::ClockSegment>,
    position_tick: Option<u64>,
    notice_until: Option<Instant>,
    renderer: Option<GliumVideoSink>,
    display: Option<glium::Display<WindowSurface>>,
    config: Option<VideoConfig>,
    title: u16,
    chapter: u16,
    chapters: u16,
    last_end_pts: u64,
    finished: bool,
    has_picture: bool,
    presented: u64,
    dropped: u64,
    last_progress: Instant,
    next_video_wake: Option<Instant>,
    background_deadline: Option<Instant>,
    last_motion: Instant,
    last_rendered: u64,
}

fn direct_chapter_restart(
    title: u16,
    current: u16,
    requested: u16,
    audio_track: u16,
    chapters: u16,
) -> Option<RestartTarget> {
    plan_chapter_restart(
        ChapterSelection {
            title,
            chapter: current,
        },
        audio_track,
        ChapterSelection {
            title,
            chapter: requested,
        },
        |selection| selection.chapter <= chapters,
    )
}

impl Player {
    fn toggle_pause(&mut self) -> Result<()> {
        if self.paused_at.is_none() && self.user_prohibited() & (1 << 19) != 0 {
            return Ok(());
        }
        self.change_pause()
    }

    fn change_pause(&mut self) -> Result<()> {
        if let Some(since) = self.paused_at.take() {
            let elapsed = since.elapsed();
            if let Some(time) = &mut self.notice_until {
                *time += elapsed;
            }
            self.menu_timing
                .set_paused(self.menu_time_origin.elapsed(), false);
            self.last_motion = Instant::now();
            self.audio.set_paused(false)?;
        } else {
            self.audio.set_paused(true)?;
            self.menu_timing
                .set_paused(self.menu_time_origin.elapsed(), true);
            self.paused_at = Some(Instant::now());
        }
        local_log(
            self.started,
            format_args!(
                "paused={} position_tick={:?}",
                self.paused_at.is_some(),
                self.position_tick
            ),
        );
        Ok(())
    }
    fn user_prohibited(&self) -> u32 {
        self.route.as_ref().map_or(0, |r| r.prohibited)
            | self
                .overlays
                .highlights
                .as_ref()
                .map_or(0, |h| h.prohibited)
    }

    fn caption(&self) -> String {
        let seconds = self.position_tick.unwrap_or(0) / 720_000;
        let time = format!("{:02}:{:02}", seconds / 60, seconds % 60);
        if let Some(route) = &self.route {
            let location = if matches!(
                route.position.domain,
                crate::dvd_navigation::Domain::Title(_)
            ) {
                format!(
                    "Title {} · Chapter {}/{}",
                    self.title, self.chapter, self.chapters
                )
            } else {
                format!("{:?} · PGC {}", route.position.domain, route.position.pgc)
            };
            let arrows = if matches!(
                route.position.domain,
                crate::dvd_navigation::Domain::Title(_)
            ) {
                "←/→ chapters"
            } else {
                "arrows select · Enter activate"
            };
            return format!(
                "dvd-p4 {time}{} · {location} · {} · {} (C) · S subtitles · T on/off · {arrows} · M menu · Space pause · J/L seek · Esc quit",
                if self.paused_at.is_some() {
                    " · Paused"
                } else {
                    ""
                },
                route.subtitle_label,
                if self.cc_channel == 0 {
                    "CC off".into()
                } else {
                    format!("CC{}", self.cc_channel)
                }
            );
        }
        format!(
            "dvd-p4 {time} · Title {} · Chapter {}/{}{} · ←/→ chapters · Home first · R restart · A audio · Space pause · J/L seek · Esc quit",
            self.title,
            self.chapter,
            self.chapters,
            if self.paused_at.is_some() {
                " · Paused"
            } else if self.finished {
                " · Finished"
            } else {
                ""
            }
        )
    }

    fn cycle_audio(&mut self) -> Result<()> {
        if self.tracks.is_empty() {
            return Ok(());
        }
        let current = self
            .tracks
            .iter()
            .position(|t| t.number == self.selected_audio)
            .unwrap_or(0);
        let next = &self.tracks[(current + 1) % self.tracks.len()];
        let number = next.number;
        let language = next.language.map_or_else(
            || "UND".into(),
            |code| String::from_utf8_lossy(&code).to_uppercase(),
        );
        let label = format!(
            "AUDIO {}  {}  {:?}  {} CH  OUT {} CH",
            number,
            language,
            next.stream.codec,
            next.stream.channels,
            self.audio.channels()
        )
        .to_uppercase();
        if number != self.selected_audio {
            let available = self.tracks.iter().fold(0_u8, |mask, track| {
                if (1..=8).contains(&track.number) {
                    mask | (1 << (track.number - 1))
                } else {
                    mask
                }
            });
            let active =
                !(self.finished || self.buffers.ended && self.audio.clock().queued_frames == 0);
            if active && self.anchored {
                let position = self
                    .timeline
                    .observe_clock(self.audio.clock())
                    .map_err(|e| invalid(format!("{e:?}")))?;
                self.position_tick = Some(position.pts_90khz.saturating_mul(8));
            }
            if let Some(target) = plan_audio_restart(
                ChapterSelection {
                    title: self.title,
                    chapter: self.chapter,
                },
                number,
                available,
                self.position_tick,
            ) {
                if active {
                    self.restart(target)?;
                } else {
                    self.selected_audio = target.audio_track;
                }
            }
        }
        self.notice_until = Some(Instant::now() + Duration::from_secs(3));
        if let Some(renderer) = &mut self.renderer {
            renderer.set_overlay(&label)?;
        }
        local_log(
            self.started,
            format_args!("audio track={number} resume_tick={:?}", self.position_tick),
        );
        Ok(())
    }

    fn seek_time(&mut self, seconds: i64) -> Result<()> {
        if self.user_prohibited() & (1 << 5) != 0 {
            return Ok(());
        }
        if self
            .route
            .as_ref()
            .is_some_and(|r| !matches!(r.position.domain, crate::dvd_navigation::Domain::Title(_)))
        {
            return Ok(());
        }
        let tick = self
            .position_tick
            .unwrap_or(0)
            .saturating_add_signed(seconds.saturating_mul(720_000));
        if self.route.is_some() {
            let tick = self.native_navigation_tick(tick)?;
            let nav = self.navigation.as_mut().ok_or("navigator absent")?;
            nav.resume_tick = Some(tick);
            let route = nav.route()?;
            self.transition(route)?;
        } else {
            if self.chapters == 0 || self.first_chapter > self.chapters {
                return Ok(());
            }
            self.restart(plan_time_restart(
                ChapterSelection {
                    title: self.title,
                    chapter: self.first_chapter,
                },
                self.selected_audio,
                tick,
            ))?;
            self.has_picture = false;
        }
        Ok(())
    }

    fn seek(&mut self, chapter: u16) -> Result<()> {
        if let Some(target) = direct_chapter_restart(
            self.title,
            self.chapter,
            chapter,
            self.selected_audio,
            self.chapters,
        ) {
            self.restart(target)?;
        }
        Ok(())
    }

    fn restart(&mut self, target: RestartTarget) -> Result<()> {
        let chapter = target.selection.chapter;
        let resume_tick = target.resume_tick;
        let epoch = self
            .buffers
            .epoch
            .checked_add(1)
            .ok_or("playback epoch overflow")?;
        // Invalidate the worker before flushing either output queue.
        let selected = self
            .tracks
            .iter()
            .find(|track| track.number == target.audio_track)
            .map(|track| track.stream);
        let desired = source_audio_config(epoch, selected);
        if self.audio.config(epoch).sample_rate != desired.sample_rate
            || self.audio.config(epoch).format != desired.format
        {
            self.audio =
                CpalAudioSink::open_local_config(desired, AUDIO_CAPACITY, self.output_preference)?;
        } else {
            self.audio.start_epoch(self.audio.config(epoch))?;
        }
        self.audio.hold_start(true)?;
        self.video_prepared = false;
        self.worker_channels
            .store(self.audio.channels(), Ordering::Release);
        self.control.seek(Request {
            route: None,
            epoch,
            chapter,
            audio: target.audio_track,
            resume_tick,
        });
        self.selected_audio = target.audio_track;
        self.buffers.reset(epoch);
        if let Some(renderer) = &mut self.renderer {
            renderer.hold_picture()?;
            renderer.flush_cadence();
        }
        self.audio.set_paused(self.paused_at.is_some())?;
        self.timeline = AudioTimeline::new(self.audio.config(epoch));
        self.position_tick = resume_tick;
        self.anchored = false;
        self.handoff = dvd_p4_player_core::video_clock::Handoff::default();
        self.last_end_pts = 0;
        self.finished = false;
        if resume_tick.is_none() {
            self.has_picture = false;
        }
        self.chapter = chapter;
        self.last_motion = Instant::now();
        self.last_rendered = 0;
        self.presented = 0;
        self.dropped = 0;
        self.background_deadline = None;
        self.last_progress = Instant::now();
        local_log(
            self.started,
            format_args!("seek epoch={epoch} chapter={chapter}"),
        );
        Ok(())
    }

    fn finish_audio(&mut self, samples: u64) -> Result<()> {
        self.audio.finish_at(samples);
        self.audio.play_pending()?;
        self.buffers.audio_ended = true;
        local_log(
            self.started,
            format_args!(
                "audio finished epoch={} sample_frames={samples}",
                self.buffers.epoch
            ),
        );
        Ok(())
    }

    #[allow(clippy::too_many_lines)] // Keep bounded media dispatch and startup handling together.
    fn receive_media(&mut self, window: &glium::winit::window::Window) -> Result<()> {
        let period = self.refresh_period();
        let deadline = budget::media_deadline(Instant::now(), self.background_deadline, period);
        let reserve =
            budget::audio_reserve(period, self.audio.config(self.buffers.epoch).sample_rate);
        // Startup keeps its existing prefill. During playback, the item cap is
        // also bounded by elapsed time and the next submission's work margin.
        for _ in 0..256 {
            if self.has_picture && self.paused_at.is_none() && Instant::now() >= deadline {
                let queued = self.audio.clock().queued_frames;
                if budget::can_yield(
                    !self.buffers.video.is_empty(),
                    self.buffers.audio_ended
                        || self.route.as_ref().is_some_and(|r| r.audio.is_none()),
                    queued,
                    reserve,
                ) {
                    break;
                }
            }
            let Some(media) = self.buffers.receive(&self.receiver)? else {
                break;
            };
            match media {
                Media::ClockSegment(segment) => {
                    self.overlays.reset_at(segment.output_start);
                    self.clock_segments.push(segment);
                }
                Media::SeekReady(tick) => {
                    self.position_tick = Some(tick);
                }
                Media::Nav(nav) => {
                    if self.overlays.nav.len() >= 64 {
                        self.buffers.defer(Media::Nav(nav));
                        break;
                    }
                    self.overlays.nav.push_back(*nav);
                }
                Media::Spu(pts, bytes) => {
                    if self.overlays.spu.len() >= 64 {
                        self.buffers.defer(Media::Spu(pts, bytes));
                        break;
                    }
                    self.overlays.spu.push_back((pts, bytes));
                }
                Media::Opened(chapters) => self.chapters = chapters,
                Media::Tracks(tracks) => {
                    if let Some(track) = tracks
                        .iter()
                        .find(|track| track.number == self.selected_audio)
                    {
                        log_selected_audio(self.started, track.stream, self.audio.channels());
                    }
                    self.tracks = tracks;
                }
                Media::Failed(error) => return Err(error.into()),
                Media::AudioFinished(samples) => self.finish_audio(samples)?,
                Media::Finished => {
                    // Audio-only input has no picture to release the startup hold.
                    self.audio.hold_start(false)?;
                    self.buffers.ended = true;
                    self.audio.play_pending()?;
                }
                Media::Video(picture) => {
                    if !self.first_video_received {
                        self.first_video_received = true;
                        local_log(
                            self.started,
                            format_args!(
                                "first video decoded epoch={} pts={}",
                                self.buffers.epoch, picture.frame.pts_90khz
                            ),
                        );
                    }
                    if !self.video_prepared {
                        self.prepare_video(&picture, window)?;
                    }
                    // A sparse audio mux can fill video before the normal audio prefill.
                    if self.buffers.video.len() == VIDEO_QUEUE {
                        self.audio.play_pending()?;
                        self.buffers.defer(Media::Video(picture));
                        break;
                    }
                    self.buffers.video.push_back(picture);
                }
                Media::Audio { output, samples } => {
                    if !self.first_audio_received {
                        self.first_audio_received = true;
                        local_log(
                            self.started,
                            format_args!(
                                "first audio decoded epoch={} frames={}",
                                self.buffers.epoch, output.sample_frames
                            ),
                        );
                    }
                    let packet = AudioData {
                        epoch: self.buffers.epoch,
                        pts_90khz: output.first_tick_720khz / 8,
                        first_sample: output.first_sample,
                        frames: u32::try_from(output.sample_frames)?,
                        samples_le: &samples,
                    };
                    let mut next = self.timeline;
                    next.accept_audio(&packet)
                        .map_err(|e| invalid(format!("{e:?}")))?;
                    if !self.anchored
                        && self.handoff.is_video_clock()
                        && let Some(tick) = self.position_tick
                    {
                        // A full video queue may already have played part of the lead.
                        self.audio.set_video_start(tick / 8);
                    }
                    match self.audio.enqueue(packet) {
                        Ok(()) => {
                            self.timeline = next;
                            if !self.anchored {
                                self.last_motion = Instant::now();
                            }
                            self.anchored = true;
                        }
                        Err(AudioSinkError::QueueFull { .. }) => {
                            // An audio-only source or a long audio lead must drain
                            // before demux can reach its first video picture.
                            self.audio.hold_start(false)?;
                            // A packet can cross the one-second startup threshold
                            // without fitting in the queue. Start the PCM already
                            // queued so the deferred packet can make progress.
                            self.audio.play_pending()?;
                            self.buffers.defer(Media::Audio { output, samples });
                            break;
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn pump(&mut self, window: &glium::winit::window::Window) -> Result<()> {
        self.next_video_wake = None;
        if self
            .notice_until
            .is_some_and(|until| Instant::now() >= until)
        {
            self.notice_until = None;
            if let Some(renderer) = &mut self.renderer {
                renderer.set_overlay("")?;
            }
        }
        self.receive_media(window)?;
        if !self.first_frame_presented && self.last_startup_log.elapsed() >= Duration::from_secs(2)
        {
            self.last_startup_log = Instant::now();
            local_log(
                self.started,
                format_args!(
                    "waiting for first frame video_decoded={} audio_decoded={} audio_queued={} video_queued={}",
                    self.first_video_received,
                    self.first_audio_received,
                    self.audio.clock().queued_frames,
                    self.buffers.video.len()
                ),
            );
        }
        if self.paused_at.is_some() {
            if !self.has_picture
                && let Some(tick) = self.position_tick
            {
                self.overlays.update(tick / 8, 1);
            }
            if !self.has_picture
                && let Some(picture) = self.buffers.video.pop_front()
            {
                self.position_tick = Some(picture.frame.pts_90khz.saturating_mul(8));
                self.last_end_pts =
                    picture.frame.pts_90khz + u64::from(picture.frame.duration_90khz);
                self.overlays.update(picture.frame.pts_90khz, 1);
                self.present(&picture, window)?;
            }
            self.refresh_output_if_room(window)?;
            return Ok(());
        }
        // Drain pre-roll overlays while audio/video before the resume point is skipped.
        // Otherwise a long seek can fill the bounded NAV/SPU queues before anchoring.
        if !self.anchored
            && let Some(tick) = self.position_tick
        {
            self.menu_tick(tick / 8)?;
        }
        // The shared sink distinguishes PCM queued for the device from PCM
        // actually playing. Keep the previous picture during that hold.
        let (buffering, lead_pts) = self.audio.local_startup_clock();
        if self.anchored && buffering {
            self.redraw_preroll()?;
            return Ok(());
        }
        self.audio.take_released_frames();
        let (clock, paused_ns) = self.audio.clock_with_pause();
        if !self.first_audio_rendered && clock.rendered_frames != 0 {
            self.first_audio_rendered = true;
            local_log(
                self.started,
                format_args!(
                    "audio rendering started queued_frames={}",
                    clock.queued_frames
                ),
            );
        }
        // The device clock advances through an authored video lead before it
        // consumes PCM. A long silent opening is still playback progress.
        if clock.rendered_frames != self.last_rendered || lead_pts.is_some() {
            self.last_motion = Instant::now();
            self.last_rendered = clock.rendered_frames;
        }
        let silent = self.route.as_ref().is_some_and(|r| r.audio.is_none());
        let progress_limit = if self.anchored { 10 } else { 120 };
        let audio_pts = if self.anchored {
            Some(
                self.timeline
                    .observe_clock(clock)
                    .map_err(|e| {
                        invalid(format!(
                            "{e:?}: clock={clock:?} timeline={:?}",
                            self.timeline
                        ))
                    })?
                    .pts_90khz,
            )
        } else {
            None
        };
        let Some(position) = self
            .handoff
            .observe(dvd_p4_player_core::video_clock::Input {
                now: Duration::from_nanos(clock.monotonic_ns.saturating_sub(paused_ns)),
                audio_pts: lead_pts.or(audio_pts),
                video_pts: self
                    .buffers
                    .video
                    .front()
                    .map(|picture| picture.frame.pts_90khz),
                audio_empty: clock.queued_frames == 0,
                video_blocked: self.buffers.video.len() == VIDEO_QUEUE,
                audio: if silent {
                    dvd_p4_player_core::video_clock::AudioState::Silent
                } else if self.buffers.audio_ended {
                    dvd_p4_player_core::video_clock::AudioState::Ended
                } else {
                    dvd_p4_player_core::video_clock::AudioState::Running
                },
            })
        else {
            if self.last_motion.elapsed() > Duration::from_secs(progress_limit) {
                return Err("local playback exceeded the audio progress timeout".into());
            }
            return Ok(());
        };
        match position.change {
            dvd_p4_player_core::video_clock::Change::Video => local_log(
                self.started,
                format_args!(
                    "audio drained; video progress clock started epoch={} pts={}",
                    self.buffers.epoch, position.pts
                ),
            ),
            dvd_p4_player_core::video_clock::Change::Audio => local_log(
                self.started,
                format_args!("audio clock resumed epoch={}", self.buffers.epoch),
            ),
            dvd_p4_player_core::video_clock::Change::None => (),
        }
        let video_clock = position.video_clock;
        let presentation = dvd_p4_player_core::PresentationClock {
            epoch: self.buffers.epoch,
            pts_90khz: position.pts,
            monotonic_ns: clock.monotonic_ns,
        };
        self.position_tick = Some(presentation.pts_90khz.saturating_mul(8));
        // Combine due DVD changes with this picture's captions before its swap.
        self.update_menu_overlays(presentation.pts_90khz);
        let lead = self
            .renderer
            .as_ref()
            .map_or(0, GliumVideoSink::field_lead_90khz);
        let policy = PresentationPolicy {
            early_tolerance_90khz: lead.max(PresentationPolicy::default().early_tolerance_90khz),
            ..PresentationPolicy::default()
        };
        // A native repeat also keeps the other parity alive for another scan.
        // Media lateness alone cannot prove that parity was displayed. Submit
        // every native unit; the whole-picture late-drop policy bounds catch-up.
        let field_pts = self
            .renderer
            .as_ref()
            .and_then(GliumVideoSink::next_unit_pts);
        if lead != 0
            && field_pts
                .is_some_and(|pts| pts <= presentation.pts_90khz.saturating_add(u64::from(lead)))
        {
            self.update_menu_texture()?;
        }
        let mut presented = if let Some(renderer) = &mut self.renderer {
            renderer.advance_field(presentation.pts_90khz.saturating_add(u64::from(lead)))?
        } else {
            false
        };
        while !presented && let Some(front) = self.buffers.video.front() {
            let decision = policy
                .decide(self.buffers.epoch, front.frame.pts_90khz, presentation)
                .map_err(|e| invalid(format!("{e:?}")))?;
            if matches!(decision, VideoDecision::WaitUntil { .. }) {
                break;
            }
            let picture = self
                .buffers
                .video
                .pop_front()
                .ok_or("video queue lost a frame")?;
            self.last_end_pts = picture.frame.pts_90khz + u64::from(picture.frame.duration_90khz);
            if video_clock {
                self.last_motion = Instant::now();
            }
            if matches!(decision, VideoDecision::DropLate { .. }) {
                self.dropped += 1;
                continue;
            }
            self.present(&picture, window)?;
            presented = true;
            // A swap can block. Obtain a fresh media clock on the next turn.
            break;
        }
        if presented {
            self.background_deadline = Some(budget::background_deadline(
                Instant::now(),
                self.refresh_period(),
            ));
        }
        if !presented {
            self.redraw_preroll()?;
        }
        let progress_limit = if video_clock { 10 } else { progress_limit };
        if !self.finished && self.last_motion.elapsed() > Duration::from_secs(progress_limit) {
            return Err(if video_clock {
                "local playback exceeded the video progress timeout"
            } else {
                "local playback exceeded the audio progress timeout"
            }
            .into());
        }
        // Progressive outputs may coalesce overdue repeats here.
        if !presented && lead == 0 {
            let due = field_pts.is_some_and(|pts| pts <= presentation.pts_90khz);
            if due {
                self.update_menu_texture()?;
            }
            if let Some(renderer) = &mut self.renderer {
                renderer.advance(presentation.pts_90khz)?;
            }
            if due {
                self.background_deadline = Some(budget::background_deadline(
                    Instant::now(),
                    self.refresh_period(),
                ));
            }
        }
        {
            let next = self
                .renderer
                .as_ref()
                .and_then(GliumVideoSink::next_unit_pts)
                .or_else(|| self.buffers.video.front().map(|p| p.frame.pts_90khz));
            if let Some(next) = next {
                let ticks = next
                    .saturating_sub(u64::from(lead))
                    .saturating_sub(presentation.pts_90khz);
                let deadline = presentation
                    .monotonic_ns
                    .saturating_add(ticks.saturating_mul(1_000_000_000) / 90_000);
                let now = Instant::now();
                let wake = now + self.audio.remaining_until(deadline);
                self.next_video_wake = Some(wake);
                self.background_deadline = budget::allow_idle_work(
                    now,
                    self.background_deadline,
                    wake,
                    self.refresh_period(),
                );
            }
        }
        self.refresh_output_if_room(window)?;
        // Caption preparation is a disposable cache for the next picture only.
        if self.background_deadline.is_some_and(|d| Instant::now() < d)
            && let Some(picture) = self.buffers.video.front()
            && let Some(index) = self.title_caption_index(self.cc_channel)
        {
            self.caption_painter.prepare(
                (picture.config.width, picture.config.height),
                &picture.captions[index],
                (picture.frame.pts_90khz / 45_000).is_multiple_of(2),
            )?;
        }
        // Keep at most two future pictures. No display submissions are queued.
        let wanted: [_; 2] = std::array::from_fn(|i| self.buffers.video.get(i).map(|p| p.frame));
        let period = self.refresh_period();
        if let Some(renderer) = &mut self.renderer {
            renderer.retain_prepared(&wanted);
            if let Some(deadline) = self.background_deadline {
                // background_deadline already subtracts a quarter-refresh.
                // Restore that part, then reserve the measured draw cost below.
                let deadline = deadline + period / 4;
                // Bound one turn's upload work as well as the display deadline.
                // A continuously due native cadence may only yield once per field,
                // so one small upload per turn cannot keep up with six per picture.
                let turn_end = Instant::now() + Duration::from_millis(4);
                while Instant::now() < turn_end {
                    let Some(picture) = self
                        .buffers
                        .video
                        .iter()
                        .take(2)
                        .find(|p| !renderer.frame_prepared(p.config, p.frame))
                    else {
                        break;
                    };
                    let prepared = renderer.prepare_frame_if_room(
                        picture.config,
                        picture.frame,
                        &picture.pixels,
                        deadline,
                        period / 4,
                    )?;
                    if prepared {
                        // Return through Winit for controls after this bounded batch.
                        let soon = Instant::now() + Duration::from_millis(1);
                        self.next_video_wake =
                            Some(self.next_video_wake.map_or(soon, |w| w.min(soon)));
                    } else {
                        break;
                    }
                }
            }
        }
        if self.buffers.ended
            && clock.queued_frames == 0
            && self.buffers.video.is_empty()
            && self
                .renderer
                .as_ref()
                .is_none_or(|r| r.next_unit_pts().is_none())
            && presentation.pts_90khz >= self.last_end_pts
            && !self.finished
        {
            self.finished = true;
            local_log(
                self.started,
                format_args!(
                    "finished epoch={} presented={} dropped={} audio={:?}",
                    self.buffers.epoch,
                    self.presented,
                    self.dropped,
                    self.audio.diagnostics()
                ),
            );
        }
        if self.finished {
            self.menu_tick(presentation.pts_90khz)?;
        } else {
            self.finish_menu_tick()?;
        }
        if !self.finished && self.last_progress.elapsed() >= Duration::from_secs(5) {
            self.last_progress = Instant::now();
            local_log(
                self.started,
                format_args!(
                    "progress epoch={} chapter={} presented={} dropped={} audio_rendered={} audio_queued={} video_queued={}",
                    self.buffers.epoch,
                    self.chapter,
                    self.presented,
                    self.dropped,
                    clock.rendered_frames,
                    clock.queued_frames,
                    self.buffers.video.len()
                ),
            );
        }
        Ok(())
    }

    fn refresh_period(&self) -> Duration {
        self.renderer
            .as_ref()
            .and_then(GliumVideoSink::refresh_period)
            .unwrap_or(Duration::from_millis(20))
    }

    fn refresh_output_if_room(&mut self, window: &glium::winit::window::Window) -> Result<()> {
        // Query after the scheduled swap, only with half a refresh interval
        // still free. Run before successor preparation to avoid starving polls.
        // Paused/still playback must keep polling.
        let idle = self.paused_at.is_some() || self.finished || !self.first_frame_presented;
        let room = self.background_deadline.is_none_or(|deadline| {
            deadline.saturating_duration_since(Instant::now()) >= self.refresh_period() / 2
        });
        if (idle || room)
            && let Some(renderer) = &mut self.renderer
        {
            self.output_pixel_aspect = renderer.refresh_output(window)?;
        }
        Ok(())
    }

    fn redraw_preroll(&self) -> Result<()> {
        if !self.has_picture
            && self.video_prepared
            && let Some(renderer) = &self.renderer
            && renderer.field_lead_90khz() != 0
        {
            // Keep the native swap queue running during the audio hold. The
            // first timed field must have the same swap latency as later fields.
            renderer.redraw()?;
        }
        Ok(())
    }

    fn prepare_video(
        &mut self,
        picture: &Picture,
        window: &glium::winit::window::Window,
    ) -> Result<()> {
        let cold = self.renderer.is_none();
        self.configure_renderer(picture, window)?;
        if cold {
            self.renderer
                .as_mut()
                .ok_or("renderer unavailable")?
                .warm_up(picture.frame, picture.cadence)?;
        }
        // Build the first overlay before the timed field, without drawing it.
        self.overlays.update(picture.frame.pts_90khz, 1);
        let position = self.position_tick;
        self.position_tick = Some(picture.frame.pts_90khz.saturating_mul(8));
        self.update_menu_texture()?;
        self.position_tick = position;
        self.renderer
            .as_mut()
            .ok_or("renderer unavailable")?
            .preroll(
                picture.frame,
                &picture.pixels,
                picture.cadence,
                self.paused_at.is_some(),
            )?;
        self.audio.set_video_start(picture.frame.pts_90khz);
        self.video_prepared = true;
        local_log(
            self.started,
            format_args!("video preroll ready epoch={}", self.buffers.epoch),
        );
        self.audio.hold_start(false)?;
        Ok(())
    }

    fn configure_renderer(
        &mut self,
        picture: &Picture,
        window: &glium::winit::window::Window,
    ) -> Result<()> {
        if self.cc_screens != picture.captions {
            let selected = self.title_caption_index(self.cc_channel);
            if selected.is_some_and(|i| {
                menu::captions_differ(Some(&self.cc_screens[i]), Some(&picture.captions[i]))
            }) {
                self.overlays.invalidate();
            }
            self.cc_screens.clone_from(&picture.captions);
        }
        if self.config != Some(picture.config) {
            if let Some(renderer) = &mut self.renderer {
                renderer.reconfigure(picture.config)?;
            } else {
                self.renderer = Some(GliumVideoSink::new(
                    self.display.take().ok_or("display unavailable")?,
                    picture.config,
                    self.output_pixel_aspect,
                )?);
            }
            self.config = Some(picture.config);
            self.overlays.invalidate();
            let renderer = self.renderer.as_mut().ok_or("renderer unavailable")?;
            self.output_pixel_aspect = renderer.refresh_output(window)?;
        }
        Ok(())
    }

    fn present(&mut self, picture: &Picture, window: &glium::winit::window::Window) -> Result<()> {
        self.configure_renderer(picture, window)?;
        // Include this picture's caption changes in its first scheduled field.
        self.update_menu_texture()?;
        let renderer = self.renderer.as_mut().ok_or("renderer unavailable")?;
        renderer.present_cadenced(picture.frame, &picture.pixels, picture.cadence)?;
        self.chapter = picture.chapter;
        self.has_picture = true;
        self.presented += 1;
        if !self.first_frame_presented {
            self.first_frame_presented = true;
            local_log(
                self.started,
                format_args!("first frame presented epoch={}", self.buffers.epoch),
            );
        }
        Ok(())
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.audio.reset();
        self.control.stop();
    }
}

#[allow(deprecated, clippy::too_many_lines)]
pub(crate) fn run(options: &Options) -> Result<()> {
    run_mode(options, options.first_play)
}
#[allow(deprecated, clippy::too_many_lines)]
fn run_mode(options: &Options, menus: bool) -> Result<()> {
    let kiosk = std::env::var_os("DVDP4_KIOSK_CHILD").is_some();
    let started = Instant::now();
    local_log(
        started,
        format_args!("startup source={:?} first_play={menus}", options.source),
    );
    let (mut navigation, initial_udf) = {
        local_log(started, format_args!("opening navigation metadata"));
        let (navigation, udf) = Navigator::open_source_with_progress(&options.source, |stage| {
            local_log(started, format_args!("navigation {stage}"));
        })?;
        (Some(navigation), Some(udf))
    };
    if navigation.is_some() {
        local_log(started, format_args!("navigation metadata ready"));
    }
    let route = navigation
        .as_mut()
        .map(|nav| {
            if menus {
                nav.start()
            } else {
                nav.machine.system[1] = options.audio - 1;
                nav.title(false, u8::try_from(options.title)?, options.chapter)?;
                nav.follow(Action::Continue, true)
            }
        })
        .transpose()?
        .flatten()
        .map(|route| {
            let route = navigation
                .as_ref()
                .ok_or("navigator absent")?
                .continuous_title_route(route)?;
            if let Some(end) = options.end_chapter {
                navigation
                    .as_ref()
                    .ok_or("navigator absent")?
                    .through_chapter(route, end)
            } else {
                Ok(route)
            }
        })
        .transpose()?
        .map(Arc::new);
    let chapter_limit = options
        .end_chapter
        .zip(route.as_ref().map(|route| route.position.title))
        .map(|(end, title)| (title, end));
    if navigation.is_some() && route.is_none() {
        local_log(
            started,
            format_args!("navigation ended without a playback route"),
        );
        return Ok(());
    }
    local_log(started, format_args!("playback route ready"));
    let audio = CpalAudioSink::open_local_config(
        source_audio_config(1, route.as_ref().and_then(|route| route.audio)),
        AUDIO_CAPACITY,
        options.output,
    )?;
    audio.hold_start(true)?;
    let output_channels = audio.channels();
    let initial_audio_config = audio.config(1);
    let worker_channels = Arc::new(AtomicU8::new(output_channels));
    local_log(
        started,
        format_args!(
            "audio ready device={} output_channels={output_channels}",
            audio.device_description()
        ),
    );
    let event_loop = EventLoop::builder().build()?;
    let (window, display, output_pixel_aspect) = dvd_p4_host::video::create_window_with_visibility(
        &event_loop,
        "dvd-p4 · Loading ISO…",
        (960, 720),
        !kiosk,
    )?;
    if kiosk {
        window.set_fullscreen(Some(glium::winit::window::Fullscreen::Borderless(
            window.current_monitor(),
        )));
        window.set_cursor_visible(false);
    }
    let mut initial = display.draw();
    initial.clear_color(0.0, 0.0, 0.0, 1.0);
    initial.finish()?;
    local_log(started, format_args!("window ready"));
    let control = Arc::new(Control::new(options.chapter));
    if route.is_some() {
        control.seek(Request {
            route: route.clone(),
            epoch: 1,
            chapter: route.as_ref().map_or(1, |route| route.position.chapter),
            audio: options.audio,
            resume_tick: None,
        });
    }
    let (sender, receiver) = mpsc::sync_channel(CHANNEL_CAPACITY);
    let worker_control = Arc::clone(&control);
    let worker_options = options.clone();
    let decode_channels = Arc::clone(&worker_channels);
    let metadata = navigation
        .as_ref()
        .map_or_else(crate::dvd_metadata::Shared::default, |nav| {
            Arc::clone(&nav.metadata)
        });
    let decode = thread::spawn(move || {
        worker(
            worker_options,
            &worker_control,
            &sender,
            &decode_channels,
            started,
            initial_udf,
            metadata,
        );
    });
    let mut player = Player {
        started,
        last_startup_log: started,
        first_video_received: false,
        first_audio_received: false,
        first_audio_rendered: false,
        first_frame_presented: false,
        first_chapter: options.chapter,
        chapter_limit,
        paused_at: None,
        cc_channel: 0,
        cc_screens: Box::new([[dvd_p4_cea608::Cell::EMPTY; 480]; 4]),
        cc_phase: false,
        caption_painter: dvd_p4_host::video::CaptionPainter::default(),
        navigation,
        route,
        overlays: Overlays::default(),
        subtitle_raster: dvd_p4_host::video::SubtitleRaster::default(),
        handoff: dvd_p4_player_core::video_clock::Handoff::default(),
        menu_timing: dvd_p4_player_core::menu_timing::MenuTiming::default(),
        menu_number: dvd_p4_host::video::MenuNumberEntry::default(),
        menu_time_origin: Instant::now(),
        cursor: (-1.0, -1.0),
        framebuffer: window.inner_size().into(),
        output_pixel_aspect,
        buffers: Buffers::new(1),
        receiver,
        control: Arc::clone(&control),
        audio,
        worker_channels,
        output_preference: options.output,
        timeline: AudioTimeline::new(initial_audio_config),
        anchored: false,
        video_prepared: false,
        tracks: Vec::new(),
        selected_audio: options.audio,
        clock_segments: Vec::new(),
        position_tick: None,
        notice_until: None,
        renderer: None,
        display: Some(display),
        config: None,
        title: options.title,
        chapter: options.chapter,
        chapters: 0,
        last_end_pts: 0,
        finished: false,
        has_picture: false,
        presented: 0,
        dropped: 0,
        last_progress: Instant::now(),
        next_video_wake: None,
        background_deadline: None,
        last_motion: Instant::now(),
        last_rendered: 0,
    };
    let failure = std::rc::Rc::new(std::cell::RefCell::new(None));
    let loop_failure = std::rc::Rc::clone(&failure);
    let mut closing = false;
    let mut caption = String::new();
    let mut kiosk_controls = kiosk.then(kiosk_child::Controls::new);
    let mut kiosk_shown = false;
    let mut cursor_visibility = dvd_p4_host::video::CursorVisibility::default();
    let outcome = event_loop.run(move |event, target| {
        if closing {
            return;
        }
        cursor_visibility.handle_event(&window, &event);
        target.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(5),
        ));
        let result: Result<()> = (|| {
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    if kiosk {
                        println!("kiosk:quit");
                        return Ok(());
                    }
                    player.control.stop();
                    player.audio.reset();
                    closing = true;
                    target.exit();
                }
                Event::WindowEvent {
                    event: WindowEvent::KeyboardInput { event, .. },
                    ..
                } if event.state == ElementState::Pressed && !event.repeat => {
                    if let Some(controls) = &mut kiosk_controls
                        && let Some(exit) =
                            controls.key(&event.logical_key, &mut player, &window)?
                    {
                        if exit {
                            player.control.stop();
                            player.audio.reset();
                            closing = true;
                            target.exit();
                        }
                        return Ok(());
                    }
                    if event.logical_key == Key::Named(NamedKey::Space) {
                        player.toggle_pause()?;
                        return Ok(());
                    }
                    if let Key::Character(text) = &event.logical_key
                        && (text.eq_ignore_ascii_case("j") || text.eq_ignore_ascii_case("l"))
                    {
                        let step = if text.as_str() == "J" || text.as_str() == "L" {
                            60
                        } else {
                            10
                        };
                        player.seek_time(if text.eq_ignore_ascii_case("j") {
                            -step
                        } else {
                            step
                        })?;
                        return Ok(());
                    }
                    if player.navigation.is_some()
                        && event.logical_key != Key::Named(NamedKey::Escape)
                    {
                        player.menu_key(&event.logical_key)?;
                        return Ok(());
                    }
                    let chapter = match event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            player.control.stop();
                            player.audio.reset();
                            closing = true;
                            target.exit();
                            None
                        }
                        Key::Named(NamedKey::ArrowRight) => Some(player.chapter.saturating_add(1)),
                        Key::Named(NamedKey::ArrowLeft) => {
                            Some(player.chapter.saturating_sub(1).max(1))
                        }
                        Key::Named(NamedKey::Home) => Some(1),
                        Key::Character(ref text) if text.eq_ignore_ascii_case("a") => {
                            player.cycle_audio()?;
                            None
                        }
                        Key::Character(ref text) if text.eq_ignore_ascii_case("r") => {
                            Some(player.chapter)
                        }
                        _ => None,
                    };
                    if let Some(chapter) = chapter {
                        player.seek(chapter)?;
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::CursorMoved { position, .. },
                    ..
                } => {
                    player.cursor = (position.x, position.y);
                    player.menu_mouse(false)?;
                }
                Event::WindowEvent {
                    event:
                        WindowEvent::MouseInput {
                            state: ElementState::Pressed,
                            button: glium::winit::event::MouseButton::Left,
                            ..
                        },
                    ..
                } => player.menu_mouse(true)?,
                Event::WindowEvent {
                    event: WindowEvent::Resized(size),
                    ..
                } => {
                    player.framebuffer = (size.width, size.height);
                    if let Some(renderer) = &player.renderer {
                        renderer.resize((size.width, size.height));
                    } else if let Some(display) = &player.display
                        && size.width > 0
                        && size.height > 0
                    {
                        display.resize((size.width, size.height));
                    }
                    window.request_redraw();
                }
                Event::WindowEvent {
                    event: WindowEvent::RedrawRequested,
                    ..
                } => {
                    if let Some(renderer) = &player.renderer {
                        renderer.redraw()?;
                    }
                }
                Event::AboutToWait => {
                    if let Some(controls) = &mut kiosk_controls
                        && controls.tick(&mut player, &window)?
                    {
                        player.control.stop();
                        player.audio.reset();
                        closing = true;
                        target.exit();
                        return Ok(());
                    }
                    player.pump(&window)?;
                    if kiosk && player.first_frame_presented && !kiosk_shown {
                        kiosk_shown = true;
                        window.set_visible(true);
                        window.focus_window();
                        println!("kiosk:ready");
                    }
                    if let Some(wake) = player.next_video_wake {
                        target.set_control_flow(ControlFlow::WaitUntil(
                            wake.min(Instant::now() + Duration::from_millis(5)),
                        ));
                    }
                    if player.navigation.as_ref().is_some_and(|n| n.stopped) {
                        player.control.stop();
                        player.audio.reset();
                        closing = true;
                        target.exit();
                    }
                    let next_caption = player.caption();
                    if next_caption != caption {
                        window.set_title(&next_caption);
                        caption = next_caption;
                    }
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(error) = result {
            *loop_failure.borrow_mut() = Some(error.to_string());
            player.control.stop();
            player.audio.reset();
            closing = true;
            target.exit();
        }
    });
    control.stop();
    decode.join().map_err(|_| "local decode worker panicked")?;
    outcome?;
    if let Some(error) = failure.borrow_mut().take() {
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_video_check_tolerates_aspect_but_not_size() {
        use dvd_p4_dvd_ifo::{Aspect, VideoAttributes};
        use dvd_p4_player_core::presentation::{ColourMatrix, PixelFormat, VideoRange};
        let ifo = VideoAttributes {
            aspect: Aspect::Wide,
            width: 720,
            height: 480,
            pan_scan_allowed: false,
            letterbox_allowed: true,
        };
        let mpeg = |width, height, display_aspect_num, display_aspect_den| VideoConfig {
            epoch: 1,
            width,
            height,
            pixel_format: PixelFormat::Yuv420Planar,
            range: VideoRange::Limited,
            matrix: ColourMatrix::Bt601,
            frame_rate_num: 30_000,
            frame_rate_den: 1_001,
            display_aspect_num,
            display_aspect_den,
        };
        assert!(!route_aspect_differs(ifo, &mpeg(720, 480, 16, 9)).unwrap());
        assert!(route_aspect_differs(ifo, &mpeg(720, 480, 4, 3)).unwrap());
        assert!(route_aspect_differs(ifo, &mpeg(352, 480, 16, 9)).is_err());
    }

    #[test]
    #[ignore = "requires generated 20-second video / 0.25-second audio: DVDP4_HOST_TAIL_ISO"]
    fn generated_forward_worker_reports_audio_end_and_tail_seek() {
        let source = image_from_env("DVDP4_HOST_TAIL_ISO");
        let mut nav = Navigator::open_source(&source).unwrap();
        nav.title(false, 1, 1).unwrap();
        let route = Arc::new(nav.follow(Action::Continue, true).unwrap().unwrap());
        for navigation in [false, true] {
            let options = Options {
                source: source.clone(),
                first_play: false,
                title: 1,
                chapter: 1,
                end_chapter: Some(1),
                audio: 1,
                output: dvd_p4_host::audio::OutputPreference::Stereo,
            };
            let control = Arc::new(Control::new(1));
            if navigation {
                control.seek(Request {
                    route: Some(Arc::clone(&route)),
                    epoch: 1,
                    chapter: 1,
                    audio: 1,
                    resume_tick: None,
                });
            }
            let (receiver, decode) = spawn_worker(options, &control, 2);
            for (epoch, target) in [(1, None), (2, Some(10 * 720_000))] {
                if epoch != 1 {
                    control.seek(Request {
                        route: navigation.then(|| Arc::clone(&route)),
                        epoch,
                        chapter: 1,
                        audio: 1,
                        resume_tick: target,
                    });
                }
                let mut frames = 0;
                let mut tail_frames = 0;
                let mut audio_frames = 0;
                let mut audio_end = None;
                loop {
                    let message = receiver.recv_timeout(Duration::from_secs(20)).unwrap();
                    assert_eq!(message.epoch, epoch);
                    match message.media {
                        Media::Audio { output, .. } => {
                            assert!(audio_end.is_none(), "PCM after completion");
                            audio_frames += output.sample_frames as u64;
                        }
                        Media::AudioFinished(samples) => {
                            assert_eq!(samples, audio_frames);
                            assert!(audio_end.replace(samples).is_none());
                        }
                        Media::Video(picture) => {
                            if let Some(tick) = target {
                                assert!(picture.frame.pts_90khz * 8 >= tick);
                            }
                            frames += 1;
                            tail_frames += u32::from(audio_end.is_some());
                        }
                        Media::Finished => break,
                        Media::Failed(error) => panic!("{error}"),
                        _ => (),
                    }
                }
                assert!(audio_end.is_some());
                assert!(
                    tail_frames > 0,
                    "audio end must precede video decoder flush"
                );
                if target.is_none() {
                    assert!(audio_frames > 0);
                    assert_eq!(frames, 600);
                } else {
                    assert_eq!(audio_frames, 0);
                }
            }
            control.stop();
            decode.join().unwrap();
        }
    }

    #[test]
    fn direct_chapter_selection_uses_shared_restart_rules() {
        let target = direct_chapter_restart(1, 1, 2, 3, 2).unwrap();
        assert_eq!(target.selection.chapter, 2);
        assert_eq!(target.audio_track, 3);
        assert_eq!(target.resume_tick, None);
        assert_eq!(
            target.kind,
            dvd_p4_player_core::control::RestartKind::Chapter
        );
        assert_eq!(direct_chapter_restart(1, 1, 0, 3, 2), None);
        assert_eq!(direct_chapter_restart(1, 1, 3, 3, 2), None);
    }

    fn worker_options(source: dvd_p4_host::drive::DriveSpec) -> Options {
        Options {
            source,
            first_play: false,
            title: 1,
            chapter: 1,
            end_chapter: None,
            audio: 1,
            output: dvd_p4_host::audio::OutputPreference::Stereo,
        }
    }

    fn spawn_worker(
        options: Options,
        control: &Arc<Control>,
        channels: u8,
    ) -> (mpsc::Receiver<Envelope>, thread::JoinHandle<()>) {
        let (sender, receiver) = mpsc::sync_channel(CHANNEL_CAPACITY);
        let control = Arc::clone(control);
        let worker = thread::spawn(move || {
            super::worker(
                options,
                &control,
                &sender,
                &AtomicU8::new(channels),
                Instant::now(),
                None,
                crate::dvd_metadata::Shared::default(),
            );
        });
        (receiver, worker)
    }

    fn image_from_env(name: &str) -> dvd_p4_host::drive::DriveSpec {
        dvd_p4_host::drive::DriveSpec::Image(
            std::env::var_os(name)
                .expect("set generated ISO path")
                .into(),
        )
    }

    #[test]
    fn caption_reset_clears_visible_and_hidden_channel_memories() {
        let control = Control::new(1);
        let (sender, _) = mpsc::sync_channel(2);
        let mut output = Output {
            started: Instant::now(),
            captions: dvd_p4_cea608::Decoder::default(),
            route: None,
            assembly: Assembly::default(),
            epoch: 1,
            control: &control,
            channel: &sender,
            format: None,
            resume_tick: None,
            audio_sample: 0,
            channels: 2,
            sample_rate_hz: 48_000,
            sample_bytes: 2,
            audio_track: 1,
        };
        // Paint-on then hidden pop-on text, independently specified odd parity.
        for pair in [[0x94, 0x29], [0xc8, 0x49], [0x94, 0x20], [0xc8, 0x49]] {
            output.captions(&[
                dvd_p4_cea608::Field { index: 0, pair },
                dvd_p4_cea608::Field { index: 1, pair },
            ]);
        }
        assert!(output.captions.screens()[0].iter().any(|c| c.glyph == 'H'));
        output.reset_captions();
        output.captions(&[
            dvd_p4_cea608::Field {
                index: 0,
                pair: [0x94, 0x2f],
            },
            dvd_p4_cea608::Field {
                index: 1,
                pair: [0x94, 0x2f],
            },
        ]);
        assert_eq!(
            output.captions.screens(),
            [[dvd_p4_cea608::Cell::EMPTY; 480]; 4]
        );
    }

    #[test]
    fn resume_trims_pcm_at_a_sample_boundary_and_rebases_the_new_epoch() {
        let control = Control::new(1);
        let (sender, receiver) = mpsc::sync_channel(2);
        let mut output = Output {
            started: Instant::now(),
            captions: dvd_p4_cea608::Decoder::default(),
            route: None,
            assembly: Assembly::default(),
            epoch: 1,
            control: &control,
            channel: &sender,
            format: None,
            resume_tick: Some(720_016),
            audio_sample: 0,
            channels: 2,
            sample_rate_hz: 48_000,
            sample_bytes: 2,
            audio_track: 1,
        };
        let packet = AudioOutput {
            first_sample: 9000,
            first_tick_720khz: 720_000,
            sample_frames: 4,
        };
        assert_eq!(resume_skip(packet, Some(720_060)), 4);
        assert_eq!(resume_skip(packet, Some(719_999)), 0);
        output.audio(packet, &(0..16).collect::<Vec<_>>()).unwrap();
        let Media::Audio {
            output: first,
            samples,
        } = receiver.recv().unwrap().media
        else {
            panic!()
        };
        assert_eq!(first.first_tick_720khz, 720_030);
        assert_eq!(first.first_sample, 0);
        assert_eq!(first.sample_frames, 2);
        assert_eq!(samples, (8..16).collect::<Vec<_>>());
        output
            .audio(
                AudioOutput {
                    first_tick_720khz: 720_060,
                    ..packet
                },
                &[0; 16],
            )
            .unwrap();
        let Media::Audio { output: next, .. } = receiver.recv().unwrap().media else {
            panic!()
        };
        assert_eq!(next.first_sample, 2);
    }

    #[test]
    #[ignore = "requires the project-generated work/ac3-dvd/ac3.iso"]
    fn generated_dvd_switch_resumes_both_tracks_at_the_same_position() {
        let options = Options {
            source: dvd_p4_host::drive::DriveSpec::Image(
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../work/ac3-dvd/ac3.iso"),
            ),
            first_play: false,
            title: 1,
            chapter: 1,
            end_chapter: None,
            audio: 1,
            output: dvd_p4_host::audio::OutputPreference::Auto,
        };
        for output_channels in [2, 6] {
            let control = Arc::new(Control::new(1));
            let (receiver, worker) = spawn_worker(options.clone(), &control, output_channels);
            for (epoch, audio, tick) in [(1, 1, None), (2, 2, Some(800_003)), (3, 1, Some(800_003))]
            {
                if epoch != 1 {
                    control.seek(Request {
                        route: None,
                        epoch,
                        chapter: 1,
                        audio,
                        resume_tick: tick,
                    });
                }
                let mut first_audio = None;
                let mut videos = 0;
                loop {
                    let envelope = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
                    assert_eq!(envelope.epoch, epoch);
                    match envelope.media {
                        Media::Tracks(tracks) => {
                            assert_eq!(tracks.len(), 2);
                            assert_eq!(tracks[0].language, Some(*b"en"));
                            assert_eq!(tracks[1].language, Some(*b"fr"));
                        }
                        Media::Audio { output, samples } => {
                            assert_eq!(
                                samples.len(),
                                output.sample_frames * usize::from(output_channels) * 2
                            );
                            if first_audio.is_none() {
                                assert_eq!(output.first_sample, 0);
                                if let Some(tick) = tick {
                                    assert!((tick..tick + 15).contains(&output.first_tick_720khz));
                                }
                                first_audio = Some(output.first_tick_720khz);
                            }
                        }
                        Media::Video(picture) => {
                            if let Some(tick) = tick {
                                assert!(picture.frame.pts_90khz * 8 >= tick);
                            }
                            videos += 1;
                        }
                        Media::Finished => break,
                        Media::Failed(error) => panic!("{error}"),
                        Media::Opened(_)
                        | Media::SeekReady(_)
                        | Media::AudioFinished(_)
                        | Media::ClockSegment(_) => (),
                        Media::Nav(_) | Media::Spu(_, _) => {
                            panic!("unexpected menu data on direct route")
                        }
                    }
                }
                assert!(first_audio.is_some());
                assert!(videos > 0);
            }
            control.stop();
            worker.join().unwrap();
        }
    }

    #[test]
    #[ignore = "requires generated subtitle disc: DVDP4_SUBTITLE_ISO"]
    #[allow(clippy::too_many_lines)] // Exercise the full route and caption state in one worker.
    fn generated_subtitle_worker_resumes_with_active_caption() {
        let options = worker_options(image_from_env("DVDP4_SUBTITLE_ISO"));
        let mut nav = crate::dvd_navigation::Navigator::open_source(&options.source).unwrap();
        nav.start().unwrap();
        let title = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap().unwrap();
        let control = Arc::new(Control::new(1));
        control.seek(Request {
            epoch: 1,
            route: Some(Arc::new(title)),
            chapter: 1,
            audio: 1,
            resume_tick: None,
        });
        let (receiver, worker) = spawn_worker(options, &control, 2);
        let mut tick = None;
        for epoch in 1..=3 {
            let mut overlays = Overlays::default();
            let mut first_audio = None;
            let mut pictures = 0;
            let mut last_caption = None;
            loop {
                let envelope = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
                assert_eq!(envelope.epoch, epoch);
                match envelope.media {
                    Media::Audio { output, .. } => {
                        if first_audio.is_none() {
                            assert_eq!(output.first_sample, 0);
                            if let Some(tick) = tick {
                                assert!((tick..tick + 15).contains(&output.first_tick_720khz));
                            }
                            first_audio = Some(output.first_tick_720khz);
                        }
                    }
                    Media::Video(picture) => {
                        if let Some(tick) = tick {
                            assert!(picture.frame.pts_90khz * 8 >= tick);
                        }
                        pictures += 1;
                    }
                    Media::Spu(pts, bytes) => {
                        last_caption = Some(pts);
                        overlays.spu.push_back((pts, bytes));
                    }
                    Media::Nav(n) => {
                        overlays.nav.push_back(*n);
                    }
                    Media::Finished => break,
                    Media::Failed(e) => panic!("{e}"),
                    _ => (),
                }
                // Same pre-roll drain as the window: do not wait for audio to anchor.
                if let Some(tick) = tick {
                    overlays.update(tick / 8, 1);
                }
            }
            assert!(pictures > 0 && first_audio.is_some());
            if epoch == 1 {
                tick = Some((last_caption.unwrap() + 90_000) * 8);
            }
            if epoch < 3 {
                let route = nav.subtitles(epoch == 2, tick.unwrap()).unwrap().unwrap();
                assert_eq!(route.subpicture, Some(1));
                control.seek(Request {
                    epoch: epoch + 1,
                    route: Some(Arc::new(route)),
                    chapter: 1,
                    audio: 1,
                    resume_tick: tick,
                });
            }
            if epoch > 1 {
                let pixels = overlays
                    .render(
                        tick.unwrap() / 8,
                        (720, 480),
                        &[0x00ff_ffff; 16],
                        false,
                        epoch == 2,
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0),
                    epoch == 2
                );
            }
        }
        control.stop();
        worker.join().unwrap();
    }

    #[test]
    #[ignore = "requires generated caption disc: DVDP4_CC_ISO"]
    fn generated_caption_worker_restores_caption_on_resume() {
        let options = worker_options(image_from_env("DVDP4_CC_ISO"));
        let mut nav = Navigator::open_source(&options.source).unwrap();
        nav.start().unwrap();
        let route = nav.activate([0x30, 2, 0, 0, 0, 1, 0, 0]).unwrap().unwrap();
        let control = Arc::new(Control::new(1));
        let tick = 5 * 720_000;
        control.seek(Request {
            epoch: 1,
            route: Some(Arc::new(route)),
            chapter: 1,
            audio: 1,
            resume_tick: Some(tick),
        });
        let (receiver, worker) = spawn_worker(options, &control, 2);
        let mut first = true;
        loop {
            match receiver
                .recv_timeout(Duration::from_secs(15))
                .unwrap()
                .media
            {
                Media::Video(picture) => {
                    assert!(picture.frame.pts_90khz * 8 >= tick);
                    if first {
                        let text: String =
                            picture.captions[0][..5].iter().map(|c| c.glyph).collect();
                        assert_eq!(text, "PAINT");
                        let mut rgba = vec![0; 720 * 480 * 4];
                        dvd_p4_host::video::paint_captions(
                            &mut rgba,
                            (720, 480),
                            &picture.captions[0],
                            true,
                        )
                        .unwrap();
                        assert!(
                            rgba.as_chunks::<4>()
                                .0
                                .iter()
                                .any(|p| p[0] != 0 && p[3] != 0)
                        );
                        first = false;
                    }
                }
                Media::Finished => break,
                Media::Failed(e) => panic!("{e}"),
                _ => (),
            }
        }
        control.stop();
        worker.join().unwrap();
        assert!(!first);
    }

    #[test]
    fn latest_seek_replaces_pending_selection() {
        let control = Control::new(1);
        control.seek(Request {
            route: None,
            epoch: 2,
            chapter: 9,
            audio: 1,
            resume_tick: None,
        });
        control.seek(Request {
            route: None,
            epoch: 3,
            chapter: 12,
            audio: 2,
            resume_tick: Some(900_001),
        });
        let request = control.next().unwrap();
        assert_eq!((request.epoch, request.chapter), (3, 12));
        assert_eq!(request.audio, 2);
        assert_eq!(request.resume_tick, Some(900_001));
        assert!(!control.current(1));
        assert!(!control.current(2));
        assert!(control.current(3));
        control.stop();
        assert!(control.next().is_none());
        assert!(!control.current(3));
    }

    #[test]
    fn seek_cancels_a_sender_with_a_full_queue() {
        let control = Arc::new(Control::new(1));
        let (sender, receiver) = mpsc::sync_channel(1);
        sender
            .send(Envelope {
                epoch: 1,
                media: Media::Opened(21),
            })
            .unwrap();
        let worker_control = Arc::clone(&control);
        let (done, completion) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = send(
                &worker_control,
                &sender,
                Envelope {
                    epoch: 1,
                    media: Media::Finished,
                },
            );
            done.send(result.unwrap_err().kind()).unwrap();
        });
        control.seek(Request {
            route: None,
            epoch: 2,
            chapter: 12,
            audio: 1,
            resume_tick: None,
        });
        assert_eq!(
            completion.recv_timeout(Duration::from_secs(2)).unwrap(),
            io::ErrorKind::Interrupted
        );
        worker.join().unwrap();
        assert_eq!(receiver.recv().unwrap().epoch, 1);
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn reset_discards_pending_and_in_flight_old_media() {
        let (sender, receiver) = mpsc::sync_channel(3);
        let mut buffers = Buffers::new(1);
        buffers.defer(Media::Failed("old failure".into()));
        buffers.ended = true;
        buffers.audio_ended = true;
        sender
            .send(Envelope {
                epoch: 1,
                media: Media::Finished,
            })
            .unwrap();
        sender
            .send(Envelope {
                epoch: 2,
                media: Media::Opened(21),
            })
            .unwrap();
        buffers.reset(2);
        assert!(!buffers.ended);
        assert!(!buffers.audio_ended);
        assert!(buffers.pending.is_none());
        assert!(matches!(
            buffers.receive(&receiver).unwrap(),
            Some(Media::Opened(21))
        ));
        assert!(buffers.receive(&receiver).unwrap().is_none());
    }

    #[test]
    fn stop_wakes_idle_decoder() {
        let control = Arc::new(Control::new(1));
        assert!(control.next().is_some());
        let worker_control = Arc::clone(&control);
        let (done, completion) = mpsc::channel();
        let worker = thread::spawn(move || done.send(worker_control.next()).unwrap());
        control.stop();
        assert!(
            completion
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_none()
        );
        worker.join().unwrap();
    }
}
