//! Local ISO presentation. The P4 transport is not involved.
use std::{
    collections::VecDeque,
    error::Error,
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::dvd_audio::AudioOutput;
use dvd_p4_companion_protocol::{
    AudioConfig, AudioData, ColourMatrix, PixelFormat, SampleFormat, VideoConfig, VideoFrame,
    VideoRange,
};
use dvd_p4_host::{
    HostDecodedFrame,
    audio::{AudioSink, AudioSinkError, CpalAudioSink},
    video::{GliumVideoSink, VideoSink},
    write_visible_frame,
};
use dvd_p4_mpeg2::{AspectRatio, MatrixCoefficients, VideoFormat};
use dvd_p4_player_core::{AudioTimeline, PresentationPolicy, VideoDecision, VideoTimestamp};
use glium::{
    Surface,
    glutin::surface::WindowSurface,
    winit::{
        event::{ElementState, Event, WindowEvent},
        event_loop::{ControlFlow, EventLoop},
        keyboard::{Key, NamedKey},
    },
};

use crate::dvd_decode::{self, Observer, Options};

const VIDEO_QUEUE: usize = 32;
const CHANNEL_CAPACITY: usize = 16;
const AUDIO_CAPACITY: u32 = 48_000;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, Debug)]
struct Request {
    epoch: u32,
    chapter: u16,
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
            request: Mutex::new(Some(Request { epoch: 1, chapter })),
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
    config: VideoConfig,
    frame: VideoFrame,
    pixels: Vec<u8>,
    chapter: u16,
}

enum Media {
    Opened(u16),
    Video(Picture),
    Audio {
        output: AudioOutput,
        samples: Vec<u8>,
    },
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
    epoch: u32,
    control: &'a Control,
    channel: &'a mpsc::SyncSender<Envelope>,
    format: Option<VideoFormat>,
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
        self.format = Some(format);
        Ok(())
    }
    fn video(
        &mut self,
        frame: HostDecodedFrame,
        pts: VideoTimestamp,
        chapter: u16,
    ) -> io::Result<()> {
        let format = self.format.ok_or_else(|| invalid("frame before format"))?;
        let config = video_config(self.epoch, format)?;
        let mut pixels = Vec::with_capacity(
            usize::try_from(
                config
                    .frame_bytes()
                    .map_err(|e| invalid(format!("{e:?}")))?,
            )
            .map_err(invalid)?,
        );
        write_visible_frame(&mut pixels, frame.layout, frame.frame.as_ref())?;
        let flags = frame.syntax.first_picture().coding.flags;
        let picture_flags = (u16::from(flags.top_field_first()) * VideoFrame::TOP_FIELD_FIRST)
            | (u16::from(flags.repeat_first_field()) * VideoFrame::REPEAT_FIRST_FIELD)
            | (u16::from(flags.progressive_frame()) * VideoFrame::PROGRESSIVE_FRAME);
        let metadata = VideoFrame {
            epoch: self.epoch,
            pts_90khz: pts.pts_90khz,
            duration_90khz: pts.duration_90khz,
            data_len: u32::try_from(pixels.len()).map_err(invalid)?,
            picture_flags,
        };
        self.emit(Media::Video(Picture {
            config,
            frame: metadata,
            pixels,
            chapter,
        }))
    }
    fn audio(&mut self, output: AudioOutput, samples: &[u8]) -> io::Result<()> {
        self.emit(Media::Audio {
            output,
            samples: samples.to_vec(),
        })
    }
}

fn worker(mut options: Options, control: &Control, channel: &mpsc::SyncSender<Envelope>) {
    while let Some(request) = control.next() {
        options.chapter = request.chapter;
        let mut output = Output {
            epoch: request.epoch,
            control,
            channel,
            format: None,
        };
        let result = dvd_decode::decode(&options, &mut output, false);
        if control.current(request.epoch) {
            let media = match result {
                Ok(()) => Media::Finished,
                Err(error) => Media::Failed(error.to_string()),
            };
            let _ = output.emit(media);
        }
    }
}

fn audio_config(epoch: u32) -> AudioConfig {
    AudioConfig {
        epoch,
        sample_rate: 48_000,
        channels: 2,
        format: SampleFormat::Signed16LittleEndian,
    }
}

fn video_config(epoch: u32, format: VideoFormat) -> io::Result<VideoConfig> {
    if format.sequence_display.is_some_and(|display| {
        display.colour_description.is_some_and(|colour| {
            !matches!(
                colour.matrix_coefficients,
                MatrixCoefficients::Unspecified
                    | MatrixCoefficients::Bt470SystemsBg
                    | MatrixCoefficients::Smpte170M
            )
        })
    }) {
        return Err(invalid("unsupported video colour matrix"));
    }
    let (num, den) = match format.aspect_ratio {
        AspectRatio::Square => (format.layout.visible_width, format.layout.visible_height),
        AspectRatio::Ratio4By3 => (4, 3),
        AspectRatio::Ratio16By9 => (16, 9),
        AspectRatio::Ratio221By1 => (221, 100),
    };
    Ok(VideoConfig {
        epoch,
        width: format.layout.visible_width,
        height: format.layout.visible_height,
        pixel_format: PixelFormat::Yuv420Planar,
        range: VideoRange::Limited,
        matrix: ColourMatrix::Bt601,
        frame_rate_num: format.frame_rate.numerator,
        frame_rate_den: format.frame_rate.denominator,
        display_aspect_num: num,
        display_aspect_den: den,
    })
}

/// All queued local media is owned by one discontinuity epoch.
struct Buffers {
    epoch: u32,
    video: VecDeque<Picture>,
    pending: Option<Envelope>,
    ended: bool,
}
impl Buffers {
    fn new(epoch: u32) -> Self {
        Self {
            epoch,
            video: VecDeque::new(),
            pending: None,
            ended: false,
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

struct Player {
    buffers: Buffers,
    receiver: mpsc::Receiver<Envelope>,
    control: Arc<Control>,
    audio: CpalAudioSink,
    timeline: AudioTimeline,
    anchored: bool,
    renderer: Option<GliumVideoSink>,
    display: Option<glium::Display<WindowSurface>>,
    config: Option<VideoConfig>,
    title: u16,
    chapter: u16,
    chapters: u16,
    tail: Option<(Instant, u64)>,
    last_end_pts: u64,
    finished: bool,
    has_picture: bool,
    presented: u64,
    dropped: u64,
    last_progress: Instant,
    last_motion: Instant,
    last_rendered: u64,
}

impl Player {
    fn caption(&self) -> String {
        format!(
            "dvd-p4 · Title {} · Chapter {}/{}{} · ←/→ chapters · Home first · R restart · Esc quit",
            self.title,
            self.chapter,
            self.chapters,
            if self.finished { " · Finished" } else { "" }
        )
    }

    fn seek(&mut self, chapter: u16) -> Result<()> {
        if chapter == 0 || chapter > self.chapters {
            return Ok(());
        }
        let epoch = self
            .buffers
            .epoch
            .checked_add(1)
            .ok_or("playback epoch overflow")?;
        // Invalidate the worker before flushing either output queue.
        self.control.seek(Request { epoch, chapter });
        self.buffers.reset(epoch);
        self.audio.start_epoch(audio_config(epoch))?;
        self.timeline = AudioTimeline::new(audio_config(epoch));
        self.anchored = false;
        self.tail = None;
        self.last_end_pts = 0;
        self.finished = false;
        self.has_picture = false;
        self.chapter = chapter;
        self.last_motion = Instant::now();
        self.last_rendered = 0;
        self.presented = 0;
        self.dropped = 0;
        self.last_progress = Instant::now();
        if let Some(renderer) = &self.renderer {
            renderer.clear()?;
        }
        eprintln!("local seek epoch={epoch} chapter={chapter}");
        Ok(())
    }

    fn receive_media(&mut self) -> Result<()> {
        // Limit each event-loop turn so controls remain responsive during decoding.
        for _ in 0..256 {
            let Some(media) = self.buffers.receive(&self.receiver)? else {
                break;
            };
            match media {
                Media::Opened(chapters) => self.chapters = chapters,
                Media::Failed(error) => return Err(error.into()),
                Media::Finished => {
                    self.buffers.ended = true;
                    self.audio.play_pending()?;
                }
                Media::Video(picture) => {
                    // A sparse audio mux can fill video before the normal audio prefill.
                    if self.buffers.video.len() == VIDEO_QUEUE {
                        self.audio.play_pending()?;
                        self.buffers.defer(Media::Video(picture));
                        break;
                    }
                    self.buffers.video.push_back(picture);
                }
                Media::Audio { output, samples } => {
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
                    match self.audio.enqueue(packet) {
                        Ok(()) => {
                            self.timeline = next;
                            self.anchored = true;
                        }
                        Err(AudioSinkError::QueueFull { .. }) => {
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

    fn pump(&mut self) -> Result<()> {
        self.receive_media()?;
        self.audio.take_released_frames();
        let clock = self.audio.clock();
        if clock.rendered_frames != self.last_rendered {
            self.last_motion = Instant::now();
            self.last_rendered = clock.rendered_frames;
        }
        if !self.finished && self.last_motion.elapsed() > Duration::from_secs(10) {
            return Err("local playback exceeded the audio progress timeout".into());
        }
        if !self.anchored {
            return Ok(());
        }
        let mut presentation = self
            .timeline
            .observe_clock(clock)
            .map_err(|e| invalid(format!("{e:?}")))?;
        if self.buffers.ended && clock.queued_frames == 0 {
            let (start, pts) = *self
                .tail
                .get_or_insert((Instant::now(), presentation.pts_90khz));
            let extra = u64::try_from(start.elapsed().as_micros())?.saturating_mul(90) / 1000;
            presentation.pts_90khz = pts.saturating_add(extra);
        }
        while let Some(front) = self.buffers.video.front() {
            let decision = PresentationPolicy::default()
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
            if matches!(decision, VideoDecision::DropLate { .. }) {
                self.dropped += 1;
                continue;
            }
            self.present(&picture)?;
        }
        if self.buffers.ended
            && clock.queued_frames == 0
            && self.buffers.video.is_empty()
            && presentation.pts_90khz >= self.last_end_pts
            && !self.finished
        {
            self.finished = true;
            eprintln!(
                "local finished epoch={} presented={} dropped={} audio={:?}",
                self.buffers.epoch,
                self.presented,
                self.dropped,
                self.audio.diagnostics()
            );
        }
        if !self.finished && self.last_progress.elapsed() >= Duration::from_secs(5) {
            self.last_progress = Instant::now();
            eprintln!(
                "local progress epoch={} chapter={} presented={} dropped={} audio_rendered={} audio_queued={} video_queued={}",
                self.buffers.epoch,
                self.chapter,
                self.presented,
                self.dropped,
                clock.rendered_frames,
                clock.queued_frames,
                self.buffers.video.len()
            );
        }
        Ok(())
    }

    fn present(&mut self, picture: &Picture) -> Result<()> {
        if self.config != Some(picture.config) {
            if let Some(renderer) = &mut self.renderer {
                renderer.reconfigure(picture.config)?;
            } else {
                self.renderer = Some(GliumVideoSink::new(
                    self.display.take().ok_or("display unavailable")?,
                    picture.config,
                )?);
            }
            self.config = Some(picture.config);
        }
        self.renderer
            .as_mut()
            .ok_or("renderer unavailable")?
            .present(picture.frame, &picture.pixels)?;
        self.chapter = picture.chapter;
        self.has_picture = true;
        self.presented += 1;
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
    let audio = CpalAudioSink::open_default(audio_config(1), AUDIO_CAPACITY)?;
    eprintln!("local audio={}", audio.device_description());
    let event_loop = EventLoop::builder().build()?;
    let (window, display) = glium::backend::glutin::SimpleWindowBuilder::new()
        .with_title("dvd-p4 · Loading ISO…")
        .with_inner_size(960, 720)
        .build(&event_loop);
    let mut initial = display.draw();
    initial.clear_color(0.0, 0.0, 0.0, 1.0);
    initial.finish()?;
    let control = Arc::new(Control::new(options.chapter));
    let (sender, receiver) = mpsc::sync_channel(CHANNEL_CAPACITY);
    let worker_control = Arc::clone(&control);
    let worker_options = options.clone();
    let decode = thread::spawn(move || worker(worker_options, &worker_control, &sender));
    let mut player = Player {
        buffers: Buffers::new(1),
        receiver,
        control: Arc::clone(&control),
        audio,
        timeline: AudioTimeline::new(audio_config(1)),
        anchored: false,
        renderer: None,
        display: Some(display),
        config: None,
        title: options.title,
        chapter: options.chapter,
        chapters: 0,
        tail: None,
        last_end_pts: 0,
        finished: false,
        has_picture: false,
        presented: 0,
        dropped: 0,
        last_progress: Instant::now(),
        last_motion: Instant::now(),
        last_rendered: 0,
    };
    let failure = std::rc::Rc::new(std::cell::RefCell::new(None));
    let loop_failure = std::rc::Rc::clone(&failure);
    let mut closing = false;
    let mut caption = String::new();
    let outcome = event_loop.run(move |event, target| {
        if closing {
            return;
        }
        target.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(5),
        ));
        let result: Result<()> = (|| {
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    player.control.stop();
                    player.audio.reset();
                    closing = true;
                    target.exit();
                }
                Event::WindowEvent {
                    event: WindowEvent::KeyboardInput { event, .. },
                    ..
                } if event.state == ElementState::Pressed && !event.repeat => {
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
                    event: WindowEvent::Resized(size),
                    ..
                } => {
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
                    if player.has_picture
                        && let Some(renderer) = &player.renderer
                    {
                        renderer.redraw()?;
                    }
                }
                Event::AboutToWait => {
                    player.pump()?;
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
    fn latest_seek_replaces_pending_selection() {
        let control = Control::new(1);
        control.seek(Request {
            epoch: 2,
            chapter: 9,
        });
        control.seek(Request {
            epoch: 3,
            chapter: 12,
        });
        let request = control.next().unwrap();
        assert_eq!((request.epoch, request.chapter), (3, 12));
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
            epoch: 2,
            chapter: 12,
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
