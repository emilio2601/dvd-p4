//! Cross-platform canonical PCM sink built on CPAL.

use std::{
    collections::VecDeque,
    error::Error,
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use cpal::{
    BufferSize, FromSample, OutputCallbackInfo, Sample, SampleFormat, SizedSample, Stream,
    StreamConfig, StreamInstant,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use dvd_p4_player_core::presentation::{
    AudioConfig, AudioData, Clock, SampleFormat as WireSampleFormat,
};

mod layout;
pub use layout::{OutputPreference, SurroundMap};
#[cfg(target_os = "linux")]
mod linux_layout;
#[cfg(target_os = "macos")]
mod macos_layout;

const CHANNELS: usize = 2;
const SAMPLE_RATE: u32 = 48_000;
const MAX_CLOCK_SEGMENTS: usize = 64;
// Hold each new epoch until decode has one second of PCM.
const START_BUFFER_FRAMES: usize = 48_000;
/// Failure to configure or feed the platform audio sink.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioSinkError {
    /// No default output device was available.
    NoOutputDevice,
    /// The device cannot accept the canonical 48 kHz stereo stream.
    UnsupportedCanonicalFormat,
    /// The supplied protocol configuration is not the canonical MVP format.
    InvalidConfiguration,
    /// A packet belongs to a different discontinuity generation.
    StaleEpoch { expected: u32, actual: u32 },
    /// A packet did not continue the absolute sample sequence.
    NonContiguous { expected: u64, actual: u64 },
    /// The bounded callback queue has insufficient free frames.
    QueueFull { available: u32, requested: u32 },
    /// PCM bytes did not match the configured channel count.
    InvalidSamples,
    /// Platform audio setup or control failed.
    Backend(String),
}

impl fmt::Display for AudioSinkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl Error for AudioSinkError {}

pub use dvd_p4_player_core::output::AudioSink;

/// Cumulative callback outcomes for end-to-end playback diagnostics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AudioDiagnostics {
    /// Media sample frames copied to the device.
    pub media_frames: u64,
    /// Media sample frames discarded because their device positions passed.
    pub late_frames: u64,
    /// Device sample frames filled with silence.
    pub silence_frames: u64,
    /// Times the queue ran empty and paused the presentation clock.
    pub stalls: u64,
    /// Time the presentation clock has spent paused on an empty queue.
    pub stalled: Duration,
}

/// CPAL-backed 48 kHz stereo or local 5.1 PCM sink.
pub struct CpalAudioSink {
    stream: Stream,
    shared: Arc<Mutex<CallbackState>>,
    underrun_events: Arc<AtomicU32>,
    started: AtomicBool,
    monotonic_origin: StreamInstant,
    device_description: String,
    channels: u8,
}

impl CpalAudioSink {
    /// Opens the default output device and starts an explicit canonical stream.
    ///
    /// # Errors
    ///
    /// Returns an error if the wire configuration is unsupported, no default
    /// device exists, the device exposes no suitable sample format, allocation
    /// overflows, or CPAL cannot create and start the stream.
    pub fn open_default(config: AudioConfig, capacity_frames: u32) -> Result<Self, AudioSinkError> {
        validate_config(config)?;
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(AudioSinkError::NoOutputDevice)?;
        Self::open_device(&device, config, capacity_frames, None)
    }

    /// Opens local DVD output with a known 5.1 map or stereo output.
    ///
    /// # Errors
    /// Returns an error if even stereo output cannot be opened.
    pub fn open_local(
        epoch: u32,
        capacity_frames: u32,
        preference: OutputPreference,
    ) -> Result<Self, AudioSinkError> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(AudioSinkError::NoOutputDevice)?;
        let map = match preference {
            OutputPreference::Stereo => None,
            OutputPreference::Surround(map) => Some(map),
            OutputPreference::Auto => detected_map(&device),
        };
        if let Some(map) = map {
            let config = AudioConfig {
                epoch,
                sample_rate: SAMPLE_RATE,
                channels: 6,
                format: WireSampleFormat::Signed16LittleEndian,
            };
            match Self::open_device(&device, config, capacity_frames, Some(map)) {
                Ok(sink) => {
                    eprintln!("local output=5.1 speaker_map={map}");
                    return Ok(sink);
                }
                Err(error) => eprintln!("local 5.1 unavailable: {error}; falling back to stereo"),
            }
        }
        Self::open_device(
            &device,
            AudioConfig {
                epoch,
                sample_rate: SAMPLE_RATE,
                channels: 2,
                format: WireSampleFormat::Signed16LittleEndian,
            },
            capacity_frames,
            None,
        )
    }

    /// Number of interleaved output channels, fixed for this device stream.
    #[must_use]
    pub const fn channels(&self) -> u8 {
        self.channels
    }

    fn open_device(
        device: &cpal::Device,
        config: AudioConfig,
        capacity_frames: u32,
        map: Option<SurroundMap>,
    ) -> Result<Self, AudioSinkError> {
        if capacity_frames == 0 {
            return Err(AudioSinkError::InvalidConfiguration);
        }
        let sample_capacity = usize::try_from(capacity_frames)
            .ok()
            .and_then(|frames| frames.checked_mul(usize::from(config.channels)))
            .ok_or(AudioSinkError::InvalidConfiguration)?;
        let device_description = device.description().map_or_else(
            |_| "unknown output device".to_owned(),
            |description| description.to_string(),
        );
        let supported = select_supported_config(device, config.channels)?;
        let sample_format = supported.sample_format();
        let mut stream_config = supported.config();
        stream_config.buffer_size = BufferSize::Default;

        let shared = Arc::new(Mutex::new(CallbackState::with_channels(
            config.epoch,
            capacity_frames,
            sample_capacity,
            usize::from(config.channels),
            map,
        )));
        let underrun_events = Arc::new(AtomicU32::new(0));
        let stream = build_stream(
            device,
            stream_config,
            sample_format,
            Arc::clone(&shared),
            Arc::clone(&underrun_events),
        )?;
        let monotonic_origin = stream.now();
        Ok(Self {
            stream,
            shared,
            underrun_events,
            started: AtomicBool::new(false),
            monotonic_origin,
            device_description,
            channels: config.channels,
        })
    }

    /// Human-readable selected output device.
    #[must_use]
    pub fn device_description(&self) -> &str {
        &self.device_description
    }

    /// Starts pending audio below the normal prefill threshold.
    ///
    /// # Errors
    /// Returns a backend error if the device cannot start.
    pub fn play_pending(&self) -> Result<(), AudioSinkError> {
        let pending = {
            let state = lock_recover(&self.shared);
            state.paused_at.is_none() && !state.samples.is_empty()
        };
        if pending
            && !self.started.swap(true, Ordering::AcqRel)
            && let Err(error) = self.stream.play()
        {
            self.started.store(false, Ordering::Release);
            return Err(AudioSinkError::Backend(error.to_string()));
        }
        Ok(())
    }

    /// Marks the last media sample of this epoch. Device silence after it is
    /// not a media underrun.
    pub fn finish_at(&self, end_sample: u64) {
        lock_recover(&self.shared).end_sample = Some(end_sample);
    }

    /// Holds queued samples and the media clock during a local user pause.
    ///
    /// # Errors
    /// Returns a backend error if the device cannot pause or resume.
    pub fn set_paused(&self, paused: bool) -> Result<(), AudioSinkError> {
        let was_paused = lock_recover(&self.shared).paused_at.is_some();
        if paused == was_paused {
            return Ok(());
        }
        if paused {
            if self.started.load(Ordering::Acquire) {
                self.stream
                    .pause()
                    .map_err(|e| AudioSinkError::Backend(e.to_string()))?;
            }
            lock_recover(&self.shared).paused_at = Some(self.stream.now());
        } else {
            lock_recover(&self.shared).resume_clock(self.stream.now());
            if self.started.load(Ordering::Acquire) {
                self.stream
                    .play()
                    .map_err(|e| AudioSinkError::Backend(e.to_string()))?;
            } else {
                self.play_pending()?;
            }
        }
        Ok(())
    }

    /// Clears queued media and starts a later discontinuity epoch without
    /// reopening the platform device.
    ///
    /// # Errors
    ///
    /// Returns an error when `config` is not the canonical sink format.
    pub fn start_epoch(&self, config: AudioConfig) -> Result<(), AudioSinkError> {
        if config.channels != self.channels
            || config.sample_rate != SAMPLE_RATE
            || config.format != WireSampleFormat::Signed16LittleEndian
        {
            return Err(AudioSinkError::InvalidConfiguration);
        }
        if self.started.swap(false, Ordering::AcqRel) {
            self.stream
                .pause()
                .map_err(|error| AudioSinkError::Backend(error.to_string()))?;
        }
        self.underrun_events.store(0, Ordering::Relaxed);
        lock_recover(&self.shared).start_epoch(config.epoch);
        Ok(())
    }

    /// Whether playback is currently held by a user pause.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        lock_recover(&self.shared).paused_at.is_some()
    }

    /// Total pause time in this epoch, including an active pause. Presentation
    /// queues use the difference from their scheduling snapshot to shift deadlines.
    #[must_use]
    pub fn pause_offset_ns(&self) -> u64 {
        let state = lock_recover(&self.shared);
        state.pause_offset_ns(self.stream.now())
    }

    /// Samples output time and pause duration from one device-clock instant.
    /// This keeps silent-video position fixed during an active pause.
    #[must_use]
    pub fn clock_with_pause(&self) -> (Clock, u64) {
        let mut state = lock_recover(&self.shared);
        let now = self.stream.now();
        let underruns = self.underrun_events.load(Ordering::Relaxed);
        state.clock_with_pause(now, self.monotonic_origin, underruns)
    }

    /// Reads the current time in the sink clock's monotonic domain.
    #[must_use]
    pub fn monotonic_now_ns(&self) -> u64 {
        u64::try_from(
            self.stream
                .now()
                .duration_since(self.monotonic_origin)
                .as_nanos(),
        )
        .unwrap_or(u64::MAX)
    }

    /// Converts a sink-clock deadline into a duration from the current host
    /// monotonic instant.
    #[must_use]
    pub fn remaining_until(&self, monotonic_ns: u64) -> Duration {
        Duration::from_nanos(monotonic_ns.saturating_sub(self.monotonic_now_ns()))
    }

    /// Returns cumulative media, late-discard, silence, and stall counts.
    #[must_use]
    pub fn diagnostics(&self) -> AudioDiagnostics {
        lock_recover(&self.shared).diagnostics
    }

    /// How long the presentation clock has been paused on an empty queue, if
    /// it is paused now.
    #[must_use]
    pub fn stalled_for(&self) -> Option<Duration> {
        lock_recover(&self.shared)
            .stalled_since
            .map(|since| since.elapsed())
    }
}

impl AudioSink for CpalAudioSink {
    type Error = AudioSinkError;

    fn start_epoch(&self, config: AudioConfig) -> Result<(), Self::Error> {
        Self::start_epoch(self, config)
    }

    fn set_paused(&self, paused: bool) -> Result<(), Self::Error> {
        Self::set_paused(self, paused)
    }

    fn available_frames(&self) -> u32 {
        let shared = lock_recover(&self.shared);
        let queued = u32::try_from(shared.samples.len() / shared.channels).unwrap_or(u32::MAX);
        shared.capacity_frames.saturating_sub(queued)
    }

    fn play_pending(&self) -> Result<(), Self::Error> {
        Self::play_pending(self)
    }

    fn enqueue(&self, packet: AudioData<'_>) -> Result<(), Self::Error> {
        let ready = {
            let mut shared = lock_recover(&self.shared);
            shared.enqueue(packet)?;
            shared.ready_to_start()
        };
        if ready
            && self
                .started
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            && let Err(error) = self.stream.play()
        {
            self.started.store(false, Ordering::Release);
            lock_recover(&self.shared).reset();
            return Err(AudioSinkError::Backend(error.to_string()));
        }
        Ok(())
    }

    fn clock(&self) -> Clock {
        self.clock_with_pause().0
    }

    fn take_released_frames(&self) -> u32 {
        let mut shared = lock_recover(&self.shared);
        let released = shared.released_frames;
        shared.released_frames = 0;
        released
    }

    fn reset(&self) {
        if self.started.swap(false, Ordering::AcqRel) {
            let _ = self.stream.pause();
        }
        self.underrun_events.store(0, Ordering::Relaxed);
        lock_recover(&self.shared).reset();
    }
}

fn validate_config(config: AudioConfig) -> Result<(), AudioSinkError> {
    if config.sample_rate == SAMPLE_RATE
        && usize::from(config.channels) == CHANNELS
        && config.format == WireSampleFormat::Signed16LittleEndian
    {
        Ok(())
    } else {
        Err(AudioSinkError::InvalidConfiguration)
    }
}

fn detected_map(device: &cpal::Device) -> Option<SurroundMap> {
    #[cfg(target_os = "macos")]
    {
        macos_layout::device_map(device)
    }
    #[cfg(target_os = "linux")]
    {
        linux_layout::device_map(device)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = device;
        None
    }
}

fn select_supported_config(
    device: &cpal::Device,
    channels: u8,
) -> Result<cpal::SupportedStreamConfig, AudioSinkError> {
    let configs = device
        .supported_output_configs()
        .map_err(|error| AudioSinkError::Backend(error.to_string()))?;
    choose_config(configs, channels).ok_or(AudioSinkError::UnsupportedCanonicalFormat)
}

fn choose_config(
    configs: impl IntoIterator<Item = cpal::SupportedStreamConfigRange>,
    channels: u8,
) -> Option<cpal::SupportedStreamConfig> {
    configs
        .into_iter()
        .filter(|config| {
            config.channels() == u16::from(channels) && config.contains_rate(SAMPLE_RATE)
        })
        .filter_map(|config| {
            format_priority(config.sample_format())
                .map(|priority| (priority, config.with_sample_rate(SAMPLE_RATE)))
        })
        .min_by_key(|(priority, _)| *priority)
        .map(|(_, config)| config)
}

const fn format_priority(format: SampleFormat) -> Option<u8> {
    match format {
        SampleFormat::I16 => Some(0),
        SampleFormat::F32 => Some(1),
        SampleFormat::F64 => Some(2),
        SampleFormat::I32 => Some(3),
        SampleFormat::U16 => Some(4),
        _ => None,
    }
}

fn build_stream(
    device: &cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    shared: Arc<Mutex<CallbackState>>,
    underrun_events: Arc<AtomicU32>,
) -> Result<Stream, AudioSinkError> {
    match format {
        SampleFormat::I16 => build_typed_stream::<i16>(device, config, shared, underrun_events),
        SampleFormat::F32 => build_typed_stream::<f32>(device, config, shared, underrun_events),
        SampleFormat::F64 => build_typed_stream::<f64>(device, config, shared, underrun_events),
        SampleFormat::I32 => build_typed_stream::<i32>(device, config, shared, underrun_events),
        SampleFormat::U16 => build_typed_stream::<u16>(device, config, shared, underrun_events),
        _ => Err(AudioSinkError::UnsupportedCanonicalFormat),
    }
}

fn build_typed_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    shared: Arc<Mutex<CallbackState>>,
    underrun_events: Arc<AtomicU32>,
) -> Result<Stream, AudioSinkError>
where
    T: SizedSample + Sample + FromSample<i16>,
{
    device
        .build_output_stream(
            config,
            move |output: &mut [T], info| {
                write_callback(output, info, &shared);
            },
            move |error| {
                underrun_events.fetch_add(1, Ordering::Relaxed);
                eprintln!("audio output error: {error}");
            },
            None,
        )
        .map_err(|error| AudioSinkError::Backend(error.to_string()))
}

fn write_callback<T>(
    output: &mut [T],
    info: &OutputCallbackInfo,
    shared: &Arc<Mutex<CallbackState>>,
) where
    T: Sample + FromSample<i16>,
{
    let silence = T::from_sample(0_i16);
    let mut state = lock_recover(shared);
    state.write_output(output, info.timestamp().playback, silence);
}

#[derive(Debug)]
struct CallbackState {
    paused_at: Option<StreamInstant>,
    paused_total_ns: u64,
    channels: usize,
    map: Option<SurroundMap>,
    epoch: u32,
    capacity_frames: u32,
    samples: VecDeque<i16>,
    next_enqueue_sample: Option<u64>,
    next_output_sample: Option<u64>,
    end_sample: Option<u64>,
    segments: VecDeque<PlaybackSegment>,
    released_frames: u32,
    underruns: u32,
    diagnostics: AudioDiagnostics,
    stalled_since: Option<Instant>,
}

impl CallbackState {
    #[cfg(test)]
    fn new(epoch: u32, capacity_frames: u32, sample_capacity: usize) -> Self {
        Self::with_channels(epoch, capacity_frames, sample_capacity, 2, None)
    }
    fn with_channels(
        epoch: u32,
        capacity_frames: u32,
        sample_capacity: usize,
        channels: usize,
        map: Option<SurroundMap>,
    ) -> Self {
        Self {
            paused_at: None,
            paused_total_ns: 0,
            channels,
            map,
            epoch,
            capacity_frames,
            samples: VecDeque::with_capacity(sample_capacity),
            next_enqueue_sample: None,
            next_output_sample: None,
            end_sample: None,
            segments: VecDeque::with_capacity(MAX_CLOCK_SEGMENTS),
            released_frames: 0,
            underruns: 0,
            diagnostics: AudioDiagnostics::default(),
            stalled_since: None,
        }
    }

    fn enqueue(&mut self, packet: AudioData<'_>) -> Result<(), AudioSinkError> {
        if packet.epoch != self.epoch {
            return Err(AudioSinkError::StaleEpoch {
                expected: self.epoch,
                actual: packet.epoch,
            });
        }
        let expected_bytes = usize::try_from(packet.frames)
            .ok()
            .and_then(|frames| frames.checked_mul(self.channels * size_of::<i16>()))
            .ok_or(AudioSinkError::InvalidSamples)?;
        if packet.frames == 0 || packet.samples_le.len() != expected_bytes {
            return Err(AudioSinkError::InvalidSamples);
        }
        let mut missing_frames = 0;
        if let Some(expected) = self.next_enqueue_sample {
            missing_frames = packet
                .first_sample
                .checked_sub(expected)
                .and_then(|missing| u32::try_from(missing).ok())
                .ok_or(AudioSinkError::NonContiguous {
                    expected,
                    actual: packet.first_sample,
                })?;
        }
        let queued_frames = u32::try_from(self.samples.len() / self.channels).unwrap_or(u32::MAX);
        let available = self.capacity_frames.saturating_sub(queued_frames);
        let requested = packet.frames.saturating_add(missing_frames);
        if requested > available {
            return Err(AudioSinkError::QueueFull {
                available,
                requested,
            });
        }
        let silence = usize::try_from(missing_frames)
            .ok()
            .and_then(|frames| frames.checked_mul(self.channels))
            .ok_or(AudioSinkError::InvalidSamples)?;
        let next_enqueue_sample = packet
            .first_sample
            .checked_add(u64::from(packet.frames))
            .ok_or(AudioSinkError::InvalidSamples)?;
        let (samples, remainder) = packet.samples_le.as_chunks::<{ size_of::<i16>() }>();
        if !remainder.is_empty() {
            return Err(AudioSinkError::InvalidSamples);
        }
        self.samples.extend(std::iter::repeat_n(0, silence));
        if let Some(map) = self.map {
            for frame in samples.as_chunks::<6>().0 {
                for index in map.indices() {
                    self.samples.push_back(i16::from_le_bytes(frame[index]));
                }
            }
        } else {
            self.samples
                .extend(samples.iter().copied().map(i16::from_le_bytes));
        }
        self.next_enqueue_sample = Some(next_enqueue_sample);
        Ok(())
    }

    fn ready_to_start(&self) -> bool {
        if self.paused_at.is_some() {
            return false;
        }
        let queued_frames = self.samples.len() / self.channels;
        let capacity_frames = usize::try_from(self.capacity_frames).unwrap_or(usize::MAX);
        let threshold = capacity_frames.min(START_BUFFER_FRAMES);
        queued_frames >= threshold
    }

    /// Fills one device buffer. Silence played because the queue ran empty
    /// owns no sample positions: the presentation clock pauses there and
    /// media resumes at the position where it stopped, so a starved source
    /// slows playback instead of losing it.
    fn write_output<T>(&mut self, output: &mut [T], starts_at: StreamInstant, silence: T)
    where
        T: Sample + FromSample<i16>,
    {
        output.fill(silence);
        if self.paused_at.is_some() {
            return;
        }
        let output_frames = output.len() / self.channels;
        let queued_frames = self.samples.len() / self.channels;
        let queue_first = self
            .next_enqueue_sample
            .unwrap_or(0)
            .saturating_sub(u64::try_from(queued_frames).unwrap_or(u64::MAX));
        let first_sample = self.next_output_sample.unwrap_or(queue_first);
        let active_frames = self.end_sample.map_or(output_frames, |end_sample| {
            usize::try_from(end_sample.saturating_sub(first_sample))
                .unwrap_or(usize::MAX)
                .min(output_frames)
        });
        if active_frames == 0 {
            return;
        }

        // Silence already submitted to the device owns these sample positions.
        // Discard any subsequently arriving media for them and return its
        // storage credit instead of stretching the presentation timeline.
        let late_frames = usize::try_from(first_sample.saturating_sub(queue_first))
            .unwrap_or(usize::MAX)
            .min(queued_frames);
        for _ in 0..late_frames * self.channels {
            self.samples.pop_front();
        }
        let queued_frames = queued_frames - late_frames;
        let queue_first =
            queue_first.saturating_add(u64::try_from(late_frames).unwrap_or(u64::MAX));
        let silence_frames = usize::try_from(queue_first.saturating_sub(first_sample))
            .unwrap_or(usize::MAX)
            .min(active_frames);
        let media_frames = (active_frames - silence_frames).min(queued_frames);
        let media_start = silence_frames * self.channels;
        let media_end = media_start + media_frames * self.channels;
        for sample in &mut output[media_start..media_end] {
            *sample = T::from_sample(self.samples.pop_front().unwrap_or(0));
        }

        let covered_frames = silence_frames.saturating_add(media_frames);
        if media_frames == 0 && queued_frames == 0 {
            if self.stalled_since.is_none() {
                self.stalled_since = Some(Instant::now());
                self.diagnostics.stalls = self.diagnostics.stalls.saturating_add(1);
            }
        } else if let Some(since) = self.stalled_since.take() {
            let stalled = since.elapsed();
            self.diagnostics.stalled = self.diagnostics.stalled.saturating_add(stalled);
        }
        let released_frames = late_frames.saturating_add(media_frames);
        self.released_frames = self
            .released_frames
            .saturating_add(u32::try_from(released_frames).unwrap_or(u32::MAX));
        self.diagnostics.media_frames = self
            .diagnostics
            .media_frames
            .saturating_add(u64::try_from(media_frames).unwrap_or(u64::MAX));
        self.diagnostics.late_frames = self
            .diagnostics
            .late_frames
            .saturating_add(u64::try_from(late_frames).unwrap_or(u64::MAX));
        self.diagnostics.silence_frames = self.diagnostics.silence_frames.saturating_add(
            u64::try_from(active_frames.saturating_sub(media_frames)).unwrap_or(u64::MAX),
        );
        self.next_output_sample =
            Some(first_sample.saturating_add(u64::try_from(covered_frames).unwrap_or(u64::MAX)));
        self.push_segment(PlaybackSegment {
            first_sample,
            frames: u32::try_from(covered_frames).unwrap_or(u32::MAX),
            starts_at,
        });
        if covered_frames < active_frames {
            self.underruns = self.underruns.saturating_add(1);
        }
    }

    fn push_segment(&mut self, segment: PlaybackSegment) {
        if self.segments.len() == MAX_CLOCK_SEGMENTS {
            self.segments.pop_front();
        }
        self.segments.push_back(segment);
    }

    fn clock(&mut self, now: StreamInstant, monotonic_ns: u64, underrun_events: u32) -> Clock {
        let now = self.paused_at.unwrap_or(now);
        while self.segments.len() > 1 && self.segments[1].starts_at <= now {
            self.segments.pop_front();
        }
        let rendered_frames = self.segments.front().map_or(0, |segment| {
            let elapsed_frames = segment_elapsed_frames(*segment, now);
            segment
                .first_sample
                .saturating_add(u64::from(elapsed_frames))
        });
        let software_queued = u64::try_from(self.samples.len() / self.channels).unwrap_or(u64::MAX);
        let device_queued = self.segments.iter().fold(0_u64, |queued, segment| {
            queued.saturating_add(u64::from(
                segment
                    .frames
                    .saturating_sub(segment_elapsed_frames(*segment, now)),
            ))
        });
        Clock {
            epoch: self.epoch,
            sample_rate: SAMPLE_RATE,
            rendered_frames,
            monotonic_ns,
            queued_frames: u32::try_from(software_queued.saturating_add(device_queued))
                .unwrap_or(u32::MAX),
            underruns: self.underruns.saturating_add(underrun_events),
        }
    }

    fn clock_with_pause(
        &mut self,
        now: StreamInstant,
        origin: StreamInstant,
        underruns: u32,
    ) -> (Clock, u64) {
        let monotonic_ns = u64::try_from(now.duration_since(origin).as_nanos()).unwrap_or(u64::MAX);
        let paused_ns = self.pause_offset_ns(now);
        (self.clock(now, monotonic_ns, underruns), paused_ns)
    }

    fn pause_offset_ns(&self, now: StreamInstant) -> u64 {
        self.paused_total_ns
            .saturating_add(self.paused_at.map_or(0, |paused| {
                u64::try_from(now.duration_since(paused).as_nanos()).unwrap_or(u64::MAX)
            }))
    }

    fn resume_clock(&mut self, now: StreamInstant) {
        if let Some(paused) = self.paused_at.take() {
            self.paused_total_ns = self.paused_total_ns.saturating_add(
                u64::try_from(now.duration_since(paused).as_nanos()).unwrap_or(u64::MAX),
            );
            let elapsed = now.duration_since(paused);
            for segment in &mut self.segments {
                segment.starts_at += elapsed;
            }
            if let Some(since) = &mut self.stalled_since {
                *since += elapsed;
            }
        }
    }

    fn reset(&mut self) {
        self.paused_at = None;
        self.paused_total_ns = 0;
        self.samples.clear();
        self.next_enqueue_sample = None;
        self.next_output_sample = None;
        self.end_sample = None;
        self.segments.clear();
        self.released_frames = 0;
        self.underruns = 0;
        self.diagnostics = AudioDiagnostics::default();
        self.stalled_since = None;
    }

    fn start_epoch(&mut self, epoch: u32) {
        let paused_at = self.paused_at;
        self.epoch = epoch;
        self.reset();
        self.paused_at = paused_at;
    }
}

#[derive(Clone, Copy, Debug)]
struct PlaybackSegment {
    first_sample: u64,
    frames: u32,
    starts_at: StreamInstant,
}

fn segment_elapsed_frames(segment: PlaybackSegment, now: StreamInstant) -> u32 {
    let elapsed = now.duration_since(segment.starts_at).as_nanos();
    let frames = elapsed
        .saturating_mul(u128::from(SAMPLE_RATE))
        .checked_div(1_000_000_000)
        .unwrap_or(0)
        .min(u128::from(segment.frames));
    u32::try_from(frames).unwrap_or(u32::MAX)
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl dvd_p4_player_core::output::VideoTiming for CpalAudioSink {
    fn is_paused(&self) -> bool {
        self.is_paused()
    }
    fn pause_offset_ns(&self) -> u64 {
        self.pause_offset_ns()
    }
    fn monotonic_now_ns(&self) -> u64 {
        self.monotonic_now_ns()
    }
    fn remaining_until(&self, monotonic_ns: u64) -> Duration {
        self.remaining_until(monotonic_ns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(epoch: u32, first_sample: u64, frames: u32, samples: &[u8]) -> AudioData<'_> {
        AudioData {
            epoch,
            pts_90khz: 0,
            first_sample,
            frames,
            samples_le: samples,
        }
    }

    #[test]
    fn silent_position_uses_one_clock_snapshot_across_pause_and_resume() {
        use dvd_p4_player_core::video_clock::SilentVideoClock;
        let mut state = CallbackState::new(1, 4800, 9600);
        let origin = StreamInstant::ZERO;
        let mut video = SilentVideoClock::default();
        let (clock, paused) = state.clock_with_pause(origin, origin, 0);
        video
            .observe(1, 90_000, clock.monotonic_ns, paused)
            .unwrap();
        state.paused_at = Some(origin + Duration::from_secs(1));
        for seconds in [1, 2, 5, 10] {
            let (clock, paused) =
                state.clock_with_pause(origin + Duration::from_secs(seconds), origin, 0);
            assert_eq!(
                video
                    .position(clock.monotonic_ns, paused)
                    .unwrap()
                    .pts_90khz,
                180_000
            );
        }
        state.resume_clock(origin + Duration::from_secs(10));
        let (clock, paused) = state.clock_with_pause(origin + Duration::from_secs(11), origin, 0);
        assert_eq!(
            video
                .position(clock.monotonic_ns, paused)
                .unwrap()
                .pts_90khz,
            270_000
        );
    }

    #[test]
    fn user_pause_holds_clock_queue_and_resume_segment_positions() {
        let mut state = CallbackState::new(1, 4800, 9600);
        state.enqueue(packet(1, 0, 4800, &vec![1; 19200])).unwrap();
        let mut output = [0_i16; 960];
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        let paused = StreamInstant::ZERO + Duration::from_millis(5);
        state.paused_at = Some(paused);
        let before = state.clock(paused, 0, 0);
        let samples = state.samples.clone();
        state.write_output(&mut output, paused + Duration::from_secs(10), 0);
        assert!(output.iter().all(|&s| s == 0));
        assert_eq!(state.samples, samples);
        assert!(!state.ready_to_start());
        assert_eq!(
            state
                .clock(paused + Duration::from_secs(10), 0, 0)
                .rendered_frames,
            before.rendered_frames
        );
        assert_eq!(
            state.pause_offset_ns(paused + Duration::from_secs(10)),
            10_000_000_000
        );
        state.resume_clock(paused + Duration::from_secs(10));
        assert_eq!(
            state.pause_offset_ns(paused + Duration::from_secs(15)),
            10_000_000_000
        );
        assert_eq!(
            state
                .clock(paused + Duration::from_secs(10), 0, 0)
                .rendered_frames,
            before.rendered_frames
        );
        assert!(state.paused_at.is_none());
        assert_eq!(
            state
                .clock(
                    paused + Duration::from_secs(10) + Duration::from_millis(5),
                    0,
                    0
                )
                .rendered_frames,
            480
        );
        state.start_epoch(2);
        assert!(state.paused_at.is_none());
    }

    #[test]
    fn paused_seek_epoch_shows_one_preview_without_consuming_audio() {
        use dvd_p4_player_core::output::{VideoGate, VideoPermit};
        let mut state = CallbackState::new(1, 4, 8);
        state.enqueue(packet(1, 0, 1, &[9, 0, 9, 0])).unwrap();
        let paused = StreamInstant::ZERO + Duration::from_secs(1);
        state.paused_at = Some(paused);
        state.start_epoch(2);
        assert_eq!(state.paused_at, Some(paused));
        assert!(state.samples.is_empty());
        state
            .enqueue(packet(2, 0, 2, &[1, 0, 2, 0, 3, 0, 4, 0]))
            .unwrap();
        let mut gate = VideoGate::new(2);
        assert_eq!(
            gate.permit(2, state.paused_at.is_some()),
            Ok(VideoPermit::Preview)
        );
        gate.presented(2).unwrap();
        let samples = state.samples.clone();
        let later = paused + Duration::from_secs(10);
        let mut output = [99_i16; 4];
        state.write_output(&mut output, later, 0);
        assert_eq!(output, [0; 4]);
        assert_eq!(state.samples, samples);
        assert_eq!(state.clock(later, 0, 0).rendered_frames, 0);
        assert!(!state.ready_to_start());
        assert_eq!(gate.permit(2, true), Ok(VideoPermit::Hold));
        state.resume_clock(later);
        assert_eq!(
            gate.permit(2, state.paused_at.is_some()),
            Ok(VideoPermit::Timed)
        );
        state.write_output(&mut output, later, 0);
        assert_eq!(output, [1, 2, 3, 4]);
        assert!(state.samples.is_empty());
    }

    #[test]
    fn six_channel_queue_maps_samples_and_counts_frames() {
        let map = "FL,FC,FR,SL,SR,LFE".parse().unwrap();
        let mut state = CallbackState::with_channels(4, 3, 18, 6, Some(map));
        let samples: Vec<_> = [10_i16, 20, 30, 40, 50, 60]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        state.enqueue(packet(4, 0, 1, &samples)).unwrap();
        state.enqueue(packet(4, 2, 1, &samples)).unwrap();
        assert!(state.ready_to_start());
        assert_eq!(
            state.samples.iter().copied().collect::<Vec<_>>(),
            [
                10, 30, 20, 50, 60, 40, 0, 0, 0, 0, 0, 0, 10, 30, 20, 50, 60, 40
            ]
        );
        assert!(matches!(
            state.enqueue(packet(4, 3, 1, &samples)),
            Err(AudioSinkError::QueueFull { .. })
        ));
        assert!(matches!(
            state.enqueue(packet(3, 0, 1, &samples)),
            Err(AudioSinkError::StaleEpoch { .. })
        ));
        assert_eq!(
            state.enqueue(packet(4, 3, 1, &[0; 4])),
            Err(AudioSinkError::InvalidSamples)
        );
        // The instant comes from CPAL's public zero/default arithmetic API.
        let now = StreamInstant::new(0, 0);
        let mut device = [0_i16; 12];
        state.write_output(&mut device, now, 0);
        assert_eq!(device, [10, 30, 20, 50, 60, 40, 0, 0, 0, 0, 0, 0]);
        let clock = state.clock(now, 0, 0);
        assert_eq!(clock.queued_frames, 3);
        assert_eq!(state.released_frames, 2);
        state.start_epoch(5);
        assert_eq!(state.channels, 6);
        assert!(state.samples.is_empty());
    }

    #[test]
    fn output_selection_requires_exact_channel_count_and_rate() {
        let range = |channels, rate, format| {
            cpal::SupportedStreamConfigRange::new(
                channels,
                rate,
                rate,
                cpal::SupportedBufferSize::Unknown,
                format,
            )
        };
        let configs = [
            range(2, 48_000, SampleFormat::I16),
            range(6, 44_100, SampleFormat::I16),
            range(8, 48_000, SampleFormat::I16),
        ];
        assert!(choose_config(configs, 6).is_none());
        assert_eq!(choose_config(configs, 2).unwrap().channels(), 2);
        assert_eq!(
            choose_config([range(6, 48_000, SampleFormat::F32)], 6)
                .unwrap()
                .channels(),
            6
        );
    }

    #[test]
    fn callback_state_accepts_exact_bounded_contiguous_pcm() {
        let mut state = CallbackState::new(4, 3, 6);
        let two_frames = [1, 0, 2, 0, 3, 0, 4, 0];
        assert!(!state.ready_to_start());
        assert_eq!(state.enqueue(packet(4, 10, 2, &two_frames)), Ok(()));
        assert!(!state.ready_to_start());
        assert_eq!(
            state.samples.iter().copied().collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(
            state.enqueue(packet(4, 13, 1, &[0; 4])),
            Err(AudioSinkError::QueueFull {
                available: 1,
                requested: 2
            })
        );
        assert_eq!(
            state.enqueue(packet(4, 12, 2, &[0; 8])),
            Err(AudioSinkError::QueueFull {
                available: 1,
                requested: 2
            })
        );
        assert_eq!(state.enqueue(packet(4, 12, 1, &[0; 4])), Ok(()));
        assert!(state.ready_to_start());
    }

    #[test]
    fn declared_audio_end_excludes_trailing_device_silence_from_underruns() {
        let mut state = CallbackState::new(4, 8, 16);
        state
            .enqueue(packet(4, 0, 2, &[1, 0, 2, 0, 3, 0, 4, 0]))
            .unwrap();
        state.end_sample = Some(2);
        let mut output = [-1_i16; 8];
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        assert_eq!(output, [1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(state.diagnostics.media_frames, 2);
        assert_eq!(state.diagnostics.silence_frames, 0);
        assert_eq!(state.underruns, 0);
        assert_eq!(state.diagnostics.stalls, 0);
        state.write_output(
            &mut output,
            StreamInstant::ZERO + Duration::from_millis(1),
            0,
        );
        assert_eq!(state.underruns, 0);
        assert_eq!(state.diagnostics.silence_frames, 0);

        state.start_epoch(5);
        assert_eq!(state.end_sample, None);
        state.enqueue(packet(5, 0, 2, &[0; 8])).unwrap();
        state.end_sample = Some(4);
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        assert_eq!(state.diagnostics.silence_frames, 2);
        assert_eq!(state.underruns, 1);
    }

    #[test]
    fn new_epoch_waits_for_start_buffer_below_sink_capacity() {
        let mut state = CallbackState::new(1, 96_000, 192_000);
        state
            .enqueue(packet(1, 0, 47_999, &vec![0; 47_999 * 4]))
            .unwrap();
        assert!(!state.ready_to_start());
        state.enqueue(packet(1, 47_999, 1, &[0; 4])).unwrap();
        assert!(state.ready_to_start());
    }

    #[test]
    fn callback_state_fills_a_skipped_sample_range_with_silence() {
        let mut state = CallbackState::new(4, 3, 6);
        assert_eq!(state.enqueue(packet(4, 10, 1, &[1, 0, 2, 0])), Ok(()));
        assert_eq!(
            state.enqueue(packet(4, 14, 1, &[3, 0, 4, 0])),
            Err(AudioSinkError::QueueFull {
                available: 2,
                requested: 4
            })
        );
        assert_eq!(state.enqueue(packet(4, 12, 1, &[3, 0, 4, 0])), Ok(()));
        assert_eq!(
            state.samples.iter().copied().collect::<Vec<_>>(),
            [1, 2, 0, 0, 3, 4]
        );
        assert_eq!(state.next_enqueue_sample, Some(13));
        assert_eq!(
            state.enqueue(packet(4, 12, 1, &[0; 4])),
            Err(AudioSinkError::NonContiguous {
                expected: 13,
                actual: 12
            })
        );
    }

    #[test]
    fn callback_state_rejects_stale_and_malformed_packets() {
        let mut state = CallbackState::new(4, 3, 6);
        assert_eq!(
            state.enqueue(packet(3, 0, 1, &[0; 4])),
            Err(AudioSinkError::StaleEpoch {
                expected: 4,
                actual: 3
            })
        );
        assert_eq!(
            state.enqueue(packet(4, 0, 1, &[0; 2])),
            Err(AudioSinkError::InvalidSamples)
        );
    }

    #[test]
    fn new_epoch_reuses_capacity_and_discards_old_clock_state() {
        let mut state = CallbackState::new(4, 3, 6);
        state.enqueue(packet(4, 10, 1, &[0; 4])).unwrap();
        state.released_frames = 1;
        state.underruns = 2;

        state.start_epoch(5);

        assert_eq!(state.epoch, 5);
        assert!(state.samples.is_empty());
        assert_eq!(state.next_enqueue_sample, None);
        assert_eq!(state.next_output_sample, None);
        assert!(state.segments.is_empty());
        assert_eq!(state.released_frames, 0);
        assert_eq!(state.underruns, 0);
        assert_eq!(state.enqueue(packet(5, 0, 1, &[0; 4])), Ok(()));
    }

    #[test]
    fn clock_counts_software_and_device_queued_media() {
        let mut state = CallbackState::new(4, 4, 8);
        state.enqueue(packet(4, 60_000, 2, &[0; 8])).unwrap();
        state.push_segment(PlaybackSegment {
            first_sample: 10,
            frames: 48_000,
            starts_at: StreamInstant::ZERO,
        });
        state.push_segment(PlaybackSegment {
            first_sample: 48_010,
            frames: 12_000,
            starts_at: StreamInstant::ZERO
                .checked_add(Duration::from_secs(2))
                .unwrap(),
        });

        let now = StreamInstant::ZERO
            .checked_add(Duration::from_millis(500))
            .unwrap();
        let clock = state.clock(now, 1, 0);

        assert_eq!(clock.rendered_frames, 24_010);
        assert_eq!(clock.queued_frames, 36_002);
    }

    #[test]
    fn callback_pauses_the_clock_on_an_empty_queue_and_resumes_in_place() {
        let mut state = CallbackState::new(4, 8, 16);
        state
            .enqueue(packet(4, 100, 2, &[1, 0, 2, 0, 3, 0, 4, 0]))
            .unwrap();
        let mut first = [99_i16; 8];
        state.write_output(&mut first, StreamInstant::ZERO, 0);

        assert_eq!(first, [1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(state.next_output_sample, Some(102));
        assert_eq!(state.released_frames, 2);
        assert_eq!(state.underruns, 1);
        assert!(
            state.stalled_since.is_none(),
            "media was output this callback"
        );

        let mut empty = [99_i16; 4];
        state.write_output(
            &mut empty,
            StreamInstant::ZERO
                .checked_add(Duration::from_millis(1))
                .unwrap(),
            0,
        );
        assert_eq!(empty, [0, 0, 0, 0]);
        assert_eq!(
            state.next_output_sample,
            Some(102),
            "silence owns no positions"
        );
        assert_eq!(state.underruns, 2);
        assert!(state.stalled_since.is_some());
        assert_eq!(state.diagnostics.stalls, 1);

        state
            .enqueue(packet(
                4,
                102,
                4,
                &[10, 0, 11, 0, 12, 0, 13, 0, 14, 0, 15, 0, 16, 0, 17, 0],
            ))
            .unwrap();
        let mut second = [99_i16; 4];
        state.write_output(
            &mut second,
            StreamInstant::ZERO
                .checked_add(Duration::from_millis(2))
                .unwrap(),
            0,
        );

        assert_eq!(
            second,
            [10, 11, 12, 13],
            "media resumes where the clock paused"
        );
        assert_eq!(state.next_output_sample, Some(104));
        assert_eq!(state.released_frames, 4);
        assert_eq!(state.diagnostics.late_frames, 0);
        assert!(state.stalled_since.is_none());
        assert_eq!(state.samples.len(), 4);
    }
}
