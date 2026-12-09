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
mod shared;
mod video_lead;
pub use layout::{OutputPreference, SurroundMap};
use shared::Shared;
use video_lead::VideoLead;
#[cfg(target_os = "linux")]
mod linux_layout;
#[cfg(target_os = "macos")]
mod macos_layout;

const SAMPLE_RATE: u32 = 48_000;
const MAX_CLOCK_SEGMENTS: usize = 64;
/// Failure to configure or feed the platform audio sink.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioSinkError {
    /// No default output device was available.
    NoOutputDevice,
    /// The device cannot accept the configured PCM stream.
    UnsupportedCanonicalFormat,
    /// The supplied protocol configuration is unsupported.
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

/// CPAL-backed interleaved PCM sink.
pub struct CpalAudioSink {
    stream: Stream,
    shared: Arc<Shared<CallbackState>>,
    underrun_events: Arc<AtomicU32>,
    started: Arc<AtomicBool>,
    device_running: AtomicBool,
    monotonic_origin: Instant,
    presentation: Mutex<Option<crate::presentation_clock::AudioPresentationReference>>,
    device_description: String,
    channels: u8,
    sample_rate: u32,
    format: WireSampleFormat,
}

impl CpalAudioSink {
    /// Report six-channel PCM formats with a known device speaker map.
    #[must_use]
    pub fn surround_formats(preference: OutputPreference) -> u8 {
        let Ok(device) = cpal::default_host()
            .default_output_device()
            .ok_or(AudioSinkError::NoOutputDevice)
        else {
            return 0;
        };
        let map = match preference {
            OutputPreference::Stereo => None,
            OutputPreference::Surround(map) => Some(map),
            OutputPreference::Auto => detected_map(&device),
        };
        if map.is_none() {
            return 0;
        }
        let mut formats = 0;
        for (rate, bits) in [(48_000, 16), (48_000, 24), (96_000, 16), (96_000, 24)] {
            let config = AudioConfig {
                epoch: 1,
                sample_rate: rate,
                channels: 6,
                format: if bits == 16 {
                    WireSampleFormat::Signed16LittleEndian
                } else {
                    WireSampleFormat::Signed24LittleEndian
                },
            };
            if select_supported_config(&device, config).is_ok() {
                formats |= dvd_p4_companion_protocol::Capabilities::surround_format_bit(rate, bits);
            }
        }
        formats
    }

    /// Open the exact proxy output format, with a known map for six channels.
    ///
    /// # Errors
    /// Returns an error if the device or requested format is unavailable.
    pub fn open_proxy(
        config: AudioConfig,
        capacity_frames: u32,
        preference: OutputPreference,
    ) -> Result<Self, AudioSinkError> {
        validate_config(config)?;
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(AudioSinkError::NoOutputDevice)?;
        let map = if config.channels == 6 {
            Some(match preference {
                OutputPreference::Stereo => return Err(AudioSinkError::UnsupportedCanonicalFormat),
                OutputPreference::Surround(map) => map,
                OutputPreference::Auto => {
                    detected_map(&device).ok_or(AudioSinkError::UnsupportedCanonicalFormat)?
                }
            })
        } else {
            None
        };
        let sink = Self::open_device(&device, config, capacity_frames, map)?;
        sink.shared.lock().use_proxy_prefill();
        Ok(sink)
    }

    /// Opens the default output device for the requested PCM stream.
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
        let map = (config.channels == 6)
            .then(|| detected_map(&device))
            .flatten();
        Self::open_device(&device, config, capacity_frames, map)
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
        Self::open_local_config(
            AudioConfig {
                epoch,
                sample_rate: SAMPLE_RATE,
                channels: 6,
                format: WireSampleFormat::Signed16LittleEndian,
            },
            capacity_frames,
            preference,
        )
    }

    /// Open a local device at the source PCM rate and width. A stereo route
    /// uses two output channels. A six-channel route uses a speaker map when
    /// one is available and otherwise uses stereo output.
    ///
    /// # Errors
    /// Returns an error if the device cannot open the requested rate and
    /// sample format, or if it has no suitable output channel layout.
    pub fn open_local_config(
        config: AudioConfig,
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
        if config.channels == 6
            && let Some(map) = map
        {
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
                epoch: config.epoch,
                sample_rate: config.sample_rate,
                channels: 2,
                format: config.format,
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

    /// PCM configuration for a new discontinuity epoch on this device.
    #[must_use]
    pub const fn config(&self, epoch: u32) -> AudioConfig {
        AudioConfig {
            epoch,
            sample_rate: self.sample_rate,
            channels: self.channels,
            format: self.format,
        }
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
        let supported = select_supported_config(device, config)?;
        let sample_format = supported.sample_format();
        let mut stream_config = supported.config();
        stream_config.buffer_size = BufferSize::Default;

        let shared = Arc::new(
            Shared::new(CallbackState::with_config(
                config,
                capacity_frames,
                sample_capacity,
                map,
            ))
            .map_err(|error| AudioSinkError::Backend(format!("audio state mutex: {error}")))?,
        );
        let underrun_events = Arc::new(AtomicU32::new(0));
        let monotonic_origin = Instant::now();
        shared.lock().prefill_at = Some(StreamInstant::ZERO);
        let started = Arc::new(AtomicBool::new(false));
        let stream = build_stream(
            device,
            stream_config,
            sample_format,
            Arc::clone(&shared),
            Arc::clone(&underrun_events),
            monotonic_origin,
            Arc::clone(&started),
        )?;
        Ok(Self {
            stream,
            shared,
            underrun_events,
            started,
            device_running: AtomicBool::new(false),
            monotonic_origin,
            presentation: Mutex::new(None),
            device_description,
            channels: config.channels,
            sample_rate: config.sample_rate,
            format: config.format,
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
            let mut state = self.shared.lock();
            if state.paused_at.is_none() && state.samples.is_empty() {
                // EOF or exhausted video credit can require silent video to
                // advance before any PCM exists in this epoch.
                state.finish_prefill(self.stream_instant());
            }
            state.paused_at.is_none() && !state.samples.is_empty()
        };
        if pending
            && !self.started.swap(true, Ordering::AcqRel)
            && let Err(error) = self.start_device()
        {
            self.started.store(false, Ordering::Release);
            return Err(error);
        }
        Ok(())
    }

    /// Earliest remaining video timestamp for local playback. Once the device
    /// starts this epoch, later pictures cannot move its origin.
    pub fn set_video_start(&self, pts: u64) {
        let mut state = self.shared.lock();
        if state.next_output_sample.is_none() && state.lead.start_pending() {
            state.lead.video_pts = Some(pts);
        }
    }

    /// During an authored video lead, prefill ends at the first silent device
    /// sample and video advances up to the timestamp of the first real PCM.
    #[must_use]
    pub fn local_startup_clock(&self) -> (bool, Option<u64>) {
        let state = self.shared.lock();
        let now = self.stream_instant();
        let position = state.lead.position(now);
        (
            state.lead.before_device_start(now) || (position.is_none() && state.is_buffering(now)),
            position,
        )
    }

    /// Holds initial device start while the local renderer prepares its first draw.
    /// Call with `true` before enqueueing PCM. Release preserves the normal
    /// prefill threshold, including an explicit pending start requested at EOF.
    /// # Errors
    /// Returns a backend error if a deferred device start fails.
    pub fn hold_start(&self, held: bool) -> Result<(), AudioSinkError> {
        self.shared.lock().start_held = held;
        if !held && self.started.load(Ordering::Acquire) && !self.is_paused() {
            self.start_device()?;
        }
        Ok(())
    }

    fn start_device(&self) -> Result<(), AudioSinkError> {
        if self.shared.lock().start_held {
            return Ok(());
        }
        if !self.device_running.swap(true, Ordering::AcqRel)
            && let Err(error) = self.stream.play()
        {
            self.device_running.store(false, Ordering::Release);
            return Err(AudioSinkError::Backend(error.to_string()));
        }
        Ok(())
    }

    fn pause_device(&self) -> Result<(), AudioSinkError> {
        if self.device_running.load(Ordering::Acquire) {
            match self.stream.pause() {
                Ok(()) => self.device_running.store(false, Ordering::Release),
                Err(error) if error.kind() == cpal::ErrorKind::UnsupportedOperation => {
                    eprintln!(
                        "audio hardware pause unavailable; callbacks hold media and output silence"
                    );
                }
                Err(error) => return Err(AudioSinkError::Backend(error.to_string())),
            }
        }
        Ok(())
    }

    /// Marks the last media sample of this epoch. Device silence after it is
    /// not a media underrun.
    pub fn finish_at(&self, end_sample: u64) {
        self.shared.lock().finish_at(end_sample);
    }

    /// Holds queued samples and the media clock during a local user pause.
    ///
    /// # Errors
    /// Returns a backend error if the device cannot pause or resume.
    pub fn set_paused(&self, paused: bool) -> Result<(), AudioSinkError> {
        let was_paused = self.shared.lock().paused_at.is_some();
        if paused == was_paused {
            return Ok(());
        }
        if paused {
            self.shared.lock().paused_at = Some(self.stream_instant());
            if self.started.load(Ordering::Acquire) {
                self.pause_device()?;
            }
        } else {
            self.shared.lock().resume_clock(self.stream_instant());
            if self.started.load(Ordering::Acquire) {
                self.start_device()?;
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
    /// Returns an error when `config` differs from the open device stream.
    pub fn start_epoch(&self, config: AudioConfig) -> Result<(), AudioSinkError> {
        if config.channels != self.channels
            || config.sample_rate != self.sample_rate
            || config.format != self.format
        {
            return Err(AudioSinkError::InvalidConfiguration);
        }
        if self.started.swap(false, Ordering::AcqRel) {
            self.pause_device()?;
        }
        self.underrun_events.store(0, Ordering::Relaxed);
        let mut state = self.shared.lock();
        let (clock, _) = state.clock_with_pause(self.stream_instant(), StreamInstant::ZERO, 0);
        eprintln!(
            "audio epoch end epoch={} queued={} media={} silence={} stalls={}",
            state.epoch,
            clock.queued_frames,
            state.diagnostics.media_frames,
            state.diagnostics.silence_frames,
            state.diagnostics.stalls
        );
        state.start_epoch(config.epoch);
        state.prefill_at = Some(self.stream_instant());
        drop(state);
        *lock_recover(&self.presentation) = None;
        Ok(())
    }

    /// Whether the open device stream can accept another epoch with this format.
    #[must_use]
    pub const fn matches_format(&self, config: AudioConfig) -> bool {
        self.channels == config.channels
            && self.sample_rate == config.sample_rate
            && self.format as u8 == config.format as u8
    }

    /// Whether playback is currently held by a user pause.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.shared.lock().paused_at.is_some()
    }

    /// Total pause and prefill time in this epoch, including an active hold. Presentation
    /// queues use the difference from their scheduling snapshot to shift deadlines.
    #[must_use]
    pub fn pause_offset_ns(&self) -> u64 {
        let state = self.shared.lock();
        state.pause_offset_ns(self.stream_instant())
    }

    /// Samples output time and pause duration from one host-clock instant.
    /// This keeps silent-video position fixed during an active pause.
    #[must_use]
    pub fn clock_with_pause(&self) -> (Clock, u64) {
        let mut state = self.shared.lock();
        let now = self.stream_instant();
        let underruns = self.underrun_events.load(Ordering::Relaxed);
        state.clock_with_pause(now, StreamInstant::ZERO, underruns)
    }

    pub(crate) fn publish_presentation_clock(
        &self,
        mut reference: crate::presentation_clock::AudioPresentationReference,
    ) {
        let mut current = lock_recover(&self.presentation);
        if let Some(previous) = *current
            && previous.position.epoch == reference.position.epoch
        {
            reference.last_pts = reference.last_pts.max(previous.last_pts);
        }
        *current = Some(reference);
    }

    /// Reads the current time in the sink clock's monotonic domain.
    #[must_use]
    pub fn monotonic_now_ns(&self) -> u64 {
        u64::try_from(self.monotonic_origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn stream_instant(&self) -> StreamInstant {
        StreamInstant::ZERO + self.monotonic_origin.elapsed()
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
        self.shared.lock().diagnostics
    }

    /// How long the presentation clock has been paused on an empty queue, if
    /// it is paused now.
    #[must_use]
    pub fn stalled_for(&self) -> Option<Duration> {
        self.shared
            .lock()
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
        let shared = self.shared.lock();
        let queued = u32::try_from(shared.samples.len() / shared.channels).unwrap_or(u32::MAX);
        shared.capacity_frames.saturating_sub(queued)
    }

    fn play_pending(&self) -> Result<(), Self::Error> {
        Self::play_pending(self)
    }

    fn enqueue(&self, packet: AudioData<'_>) -> Result<(), Self::Error> {
        let ready = {
            let mut shared = self.shared.lock();
            shared.enqueue(packet)?;
            shared.ready_to_start()
        };
        if ready
            && self
                .started
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            && let Err(error) = self.start_device()
        {
            self.started.store(false, Ordering::Release);
            self.shared.lock().reset();
            *lock_recover(&self.presentation) = None;
            return Err(AudioSinkError::Backend(error.to_string()));
        }
        Ok(())
    }

    fn clock(&self) -> Clock {
        self.clock_with_pause().0
    }

    fn take_released_frames(&self) -> u32 {
        let mut shared = self.shared.lock();
        let released = shared.released_frames;
        shared.released_frames = 0;
        released
    }

    fn reset(&self) {
        if self.started.swap(false, Ordering::AcqRel) {
            let _ = self.pause_device();
        }
        self.underrun_events.store(0, Ordering::Relaxed);
        self.shared.lock().reset();
    }
}

fn validate_config(config: AudioConfig) -> Result<(), AudioSinkError> {
    if config.is_supported() {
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
    config: AudioConfig,
) -> Result<cpal::SupportedStreamConfig, AudioSinkError> {
    let configs = device
        .supported_output_configs()
        .map_err(|error| AudioSinkError::Backend(error.to_string()))?;
    choose_config(configs, config).ok_or(AudioSinkError::UnsupportedCanonicalFormat)
}

fn choose_config(
    configs: impl IntoIterator<Item = cpal::SupportedStreamConfigRange>,
    requested: AudioConfig,
) -> Option<cpal::SupportedStreamConfig> {
    configs
        .into_iter()
        .filter(|config| {
            config.channels() == u16::from(requested.channels)
                && config.contains_rate(requested.sample_rate)
        })
        .filter_map(|config| {
            format_priority(config.sample_format(), requested.format)
                .map(|priority| (priority, config.with_sample_rate(requested.sample_rate)))
        })
        .min_by_key(|(priority, _)| *priority)
        .map(|(_, config)| config)
}

const fn format_priority(format: SampleFormat, wire: WireSampleFormat) -> Option<u8> {
    match (wire, format) {
        (WireSampleFormat::Signed16LittleEndian, SampleFormat::I16)
        | (WireSampleFormat::Signed24LittleEndian, SampleFormat::I32) => Some(0),
        (_, SampleFormat::F32) => Some(1),
        (_, SampleFormat::F64) => Some(2),
        (WireSampleFormat::Signed16LittleEndian, SampleFormat::I32) => Some(3),
        (WireSampleFormat::Signed16LittleEndian, SampleFormat::U16) => Some(4),
        _ => None,
    }
}

fn build_stream(
    device: &cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    shared: Arc<Shared<CallbackState>>,
    underrun_events: Arc<AtomicU32>,
    monotonic_origin: Instant,
    started: Arc<AtomicBool>,
) -> Result<Stream, AudioSinkError> {
    match format {
        SampleFormat::I16 => build_typed_stream::<i16>(
            device,
            config,
            shared,
            underrun_events,
            monotonic_origin,
            started,
        ),
        SampleFormat::F32 => build_typed_stream::<f32>(
            device,
            config,
            shared,
            underrun_events,
            monotonic_origin,
            started,
        ),
        SampleFormat::F64 => build_typed_stream::<f64>(
            device,
            config,
            shared,
            underrun_events,
            monotonic_origin,
            started,
        ),
        SampleFormat::I32 => build_typed_stream::<i32>(
            device,
            config,
            shared,
            underrun_events,
            monotonic_origin,
            started,
        ),
        SampleFormat::U16 => build_typed_stream::<u16>(
            device,
            config,
            shared,
            underrun_events,
            monotonic_origin,
            started,
        ),
        _ => Err(AudioSinkError::UnsupportedCanonicalFormat),
    }
}

fn build_typed_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    shared: Arc<Shared<CallbackState>>,
    underrun_events: Arc<AtomicU32>,
    monotonic_origin: Instant,
    started: Arc<AtomicBool>,
) -> Result<Stream, AudioSinkError>
where
    T: SizedSample + Sample + FromSample<i32>,
{
    let mut scheduling_initialized = false;
    device
        .build_output_stream(
            config,
            move |output: &mut [T], info| {
                if !scheduling_initialized {
                    scheduling_initialized = true;
                    crate::realtime::promote_audio();
                }
                write_callback(output, info, &shared, monotonic_origin.elapsed(), &started);
            },
            move |error| {
                underrun_events.fetch_add(1, Ordering::Relaxed);
                crate::diagnostic_log!("audio output error: {error}");
            },
            None,
        )
        .map_err(|error| AudioSinkError::Backend(error.to_string()))
}

fn write_callback<T>(
    output: &mut [T],
    info: &OutputCallbackInfo,
    shared: &Arc<Shared<CallbackState>>,
    elapsed: Duration,
    started: &AtomicBool,
) where
    T: Sample + FromSample<i32>,
{
    let silence = T::from_sample(0_i32);
    let timestamp = info.timestamp();
    let playback = callback_playback_instant(elapsed, timestamp.callback, timestamp.playback);
    let mut state = shared.lock();
    write_callback_buffer(
        &mut state,
        output,
        playback,
        silence,
        started.load(Ordering::Acquire),
    );
}

// An unsupported hardware pause leaves callbacks active. This gate keeps a
// new epoch's PCM queued until prefill starts, and reset emits only silence.
fn write_callback_buffer<T>(
    state: &mut CallbackState,
    output: &mut [T],
    playback: StreamInstant,
    silence: T,
    started: bool,
) where
    T: Sample + FromSample<i32>,
{
    if started && !state.start_held {
        state.write_output(output, playback, silence);
    } else {
        output.fill(silence);
    }
}

// CPAL 0.18.2 OutputStreamTimestamp: callback is invocation time, playback is
// predicted DAC time. Use their difference as latency in the host domain.
// The Pi ALSA stream clock reports zero just after resume. It is not the host
// presentation clock. The timeline still rejects regressed sample counters.
fn callback_playback_instant(
    elapsed: Duration,
    callback: StreamInstant,
    playback: StreamInstant,
) -> StreamInstant {
    let time = if playback >= callback {
        elapsed.saturating_add(playback.duration_since(callback))
    } else {
        elapsed.saturating_sub(callback.duration_since(playback))
    };
    StreamInstant::ZERO + time
}

#[derive(Debug)]
struct CallbackState {
    lead: VideoLead,
    start_held: bool,
    // Video waits for the first PCM callback, including its device latency.
    prefill_at: Option<StreamInstant>,
    paused_at: Option<StreamInstant>,
    paused_total_ns: u64,
    channels: usize,
    sample_rate: u32,
    format: WireSampleFormat,
    map: Option<SurroundMap>,
    epoch: u32,
    capacity_frames: u32,
    prefill_frames: u32,
    samples: VecDeque<i32>,
    next_enqueue_sample: Option<u64>,
    next_output_sample: Option<u64>,
    end_sample: Option<u64>,
    segments: VecDeque<PlaybackSegment>,
    released_frames: u32,
    underruns: u32,
    diagnostics: AudioDiagnostics,
    stalled_since: Option<Instant>,
    pending_silence: Option<PendingSilence>,
}

#[derive(Debug)]
struct PendingSilence {
    first_sample: u64,
    frames: u64,
    callbacks: u32,
    stall: bool,
}

impl CallbackState {
    #[cfg(test)]
    fn new(epoch: u32, capacity_frames: u32, sample_capacity: usize) -> Self {
        Self::with_channels(epoch, capacity_frames, sample_capacity, 2, None)
    }
    #[cfg(test)]
    fn with_channels(
        epoch: u32,
        capacity_frames: u32,
        sample_capacity: usize,
        channels: usize,
        map: Option<SurroundMap>,
    ) -> Self {
        Self::with_config(
            AudioConfig {
                epoch,
                sample_rate: SAMPLE_RATE,
                channels: u8::try_from(channels).expect("test channel count"),
                format: WireSampleFormat::Signed16LittleEndian,
            },
            capacity_frames,
            sample_capacity,
            map,
        )
    }

    fn with_config(
        config: AudioConfig,
        capacity_frames: u32,
        sample_capacity: usize,
        map: Option<SurroundMap>,
    ) -> Self {
        Self {
            lead: VideoLead::default(),
            start_held: false,
            prefill_at: None,
            paused_at: None,
            paused_total_ns: 0,
            channels: usize::from(config.channels),
            sample_rate: config.sample_rate,
            format: config.format,
            map,
            epoch: config.epoch,
            capacity_frames,
            prefill_frames: config.sample_rate.min(48_000),
            samples: VecDeque::with_capacity(sample_capacity),
            next_enqueue_sample: None,
            next_output_sample: None,
            end_sample: None,
            segments: VecDeque::with_capacity(MAX_CLOCK_SEGMENTS),
            released_frames: 0,
            underruns: 0,
            diagnostics: AudioDiagnostics::default(),
            stalled_since: None,
            pending_silence: None,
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
            .and_then(|frames| frames.checked_mul(self.channels * self.format.bytes_per_sample()))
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
        self.samples.extend(std::iter::repeat_n(0, silence));
        for frame in packet
            .samples_le
            .chunks_exact(self.channels * self.format.bytes_per_sample())
        {
            let mut decoded = [0_i32; 8];
            for (channel, sample) in decoded.iter_mut().enumerate().take(self.channels) {
                let at = channel * self.format.bytes_per_sample();
                *sample = match self.format {
                    WireSampleFormat::Signed16LittleEndian => {
                        i32::from(i16::from_le_bytes([frame[at], frame[at + 1]])) << 16
                    }
                    WireSampleFormat::Signed24LittleEndian => {
                        i32::from_le_bytes([0, frame[at], frame[at + 1], frame[at + 2]])
                    }
                };
            }
            if let Some(map) = self.map {
                for index in map.indices() {
                    self.samples.push_back(decoded[index]);
                }
            } else {
                self.samples
                    .extend(decoded[..self.channels].iter().copied());
            }
        }
        self.lead.audio_pts.get_or_insert(packet.pts_90khz);
        self.next_enqueue_sample = Some(next_enqueue_sample);
        // Returning PCM proves the previous empty interval was an underrun.
        self.pending_silence = None;
        Ok(())
    }

    fn finish_at(&mut self, end_sample: u64) {
        self.end_sample = Some(end_sample);
        if let Some(pending) = self.pending_silence.take()
            && pending.first_sample == end_sample
        {
            // EOF can arrive after a long video tail. Only now can these
            // callbacks be classified as device silence after the final PCM.
            self.diagnostics.silence_frames = self
                .diagnostics
                .silence_frames
                .saturating_sub(pending.frames);
            self.underruns = self.underruns.saturating_sub(pending.callbacks);
            self.diagnostics.stalls = self
                .diagnostics
                .stalls
                .saturating_sub(u64::from(pending.stall));
            self.stalled_since = None;
        }
    }

    fn use_proxy_prefill(&mut self) {
        // Keep startup reserve separate from the receive queue capacity.
        // Exhausted video credit can start playback before this half second.
        self.prefill_frames = self.sample_rate / 2;
    }

    fn ready_to_start(&self) -> bool {
        if self.paused_at.is_some() {
            return false;
        }
        let queued_frames = self.samples.len() / self.channels;
        let capacity_frames = usize::try_from(self.capacity_frames).unwrap_or(usize::MAX);
        let threshold =
            capacity_frames.min(usize::try_from(self.prefill_frames).unwrap_or(usize::MAX));
        queued_frames >= threshold
    }

    /// Fills one device buffer. Silence played because the queue ran empty
    /// owns no sample positions: the presentation clock pauses there and
    /// media resumes at the position where it stopped, so a starved source
    /// slows playback instead of losing it.
    fn write_output<T>(&mut self, output: &mut [T], starts_at: StreamInstant, silence: T)
    where
        T: Sample + FromSample<i32>,
    {
        output.fill(silence);
        if self.paused_at.is_some() {
            return;
        }
        self.finish_prefill(starts_at);
        let (output, starts_at) = if self.next_output_sample.is_none() && !self.samples.is_empty() {
            let prefix =
                self.lead
                    .prefix(starts_at, output.len() / self.channels, self.sample_rate);
            let rest = &mut output[prefix * self.channels..];
            if rest.is_empty() {
                return;
            }
            let offset_ns = (prefix as u64 * 1_000_000_000) / u64::from(self.sample_rate);
            (rest, starts_at + Duration::from_nanos(offset_ns))
        } else {
            (output, starts_at)
        };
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
            let pending = self.pending_silence.get_or_insert(PendingSilence {
                first_sample: first_sample
                    .saturating_add(u64::try_from(covered_frames).unwrap_or(u64::MAX)),
                frames: 0,
                callbacks: 0,
                stall: false,
            });
            pending.frames = pending
                .frames
                .saturating_add(u64::try_from(active_frames - covered_frames).unwrap_or(u64::MAX));
            pending.callbacks = pending.callbacks.saturating_add(1);
            pending.stall |= self.stalled_since.is_some();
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
            let elapsed_frames = segment_elapsed_frames(*segment, now, self.sample_rate);
            segment
                .first_sample
                .saturating_add(u64::from(elapsed_frames))
        });
        let software_queued = u64::try_from(self.samples.len() / self.channels).unwrap_or(u64::MAX);
        let device_queued = self.segments.iter().fold(0_u64, |queued, segment| {
            queued.saturating_add(u64::from(
                segment.frames.saturating_sub(segment_elapsed_frames(
                    *segment,
                    now,
                    self.sample_rate,
                )),
            ))
        });
        Clock {
            epoch: self.epoch,
            sample_rate: self.sample_rate,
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

    fn is_buffering(&self, now: StreamInstant) -> bool {
        // A callback submits PCM ahead of its device playback time. Keep the
        // first picture held until that time, as later pictures use consumed
        // samples too. A user pause still permits one preview.
        self.paused_at.is_none()
            && (self.prefill_at.is_some()
                || self
                    .segments
                    .front()
                    .is_some_and(|segment| now < segment.starts_at))
    }

    fn finish_prefill(&mut self, now: StreamInstant) {
        if let Some(prefill) = self.prefill_at.take() {
            self.paused_total_ns = self.paused_total_ns.saturating_add(
                u64::try_from(now.duration_since(prefill).as_nanos()).unwrap_or(u64::MAX),
            );
        }
    }

    fn pause_offset_ns(&self, now: StreamInstant) -> u64 {
        self.paused_total_ns.saturating_add(
            self.prefill_at.or(self.paused_at).map_or(0, |paused| {
                u64::try_from(now.duration_since(paused).as_nanos()).unwrap_or(u64::MAX)
            }),
        )
    }

    fn resume_clock(&mut self, now: StreamInstant) {
        if let Some(paused) = self.paused_at.take() {
            // A user pause during prefill is already included in that hold.
            if self.prefill_at.is_none() {
                self.paused_total_ns = self.paused_total_ns.saturating_add(
                    u64::try_from(now.duration_since(paused).as_nanos()).unwrap_or(u64::MAX),
                );
            }
            let elapsed = now.duration_since(paused);
            self.lead.resume(elapsed);
            for segment in &mut self.segments {
                segment.starts_at += elapsed;
            }
            if let Some(since) = &mut self.stalled_since {
                *since += elapsed;
            }
        }
    }

    fn reset(&mut self) {
        self.lead = VideoLead::default();
        self.prefill_at = None;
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
        self.pending_silence = None;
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

fn segment_elapsed_frames(segment: PlaybackSegment, now: StreamInstant, sample_rate: u32) -> u32 {
    let elapsed = now.duration_since(segment.starts_at).as_nanos();
    let frames = elapsed
        .saturating_mul(u128::from(sample_rate))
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
    fn presentation_clock(&self) -> Option<dvd_p4_player_core::PresentationClock> {
        // Sample the device after selecting the reference. A newer published
        // reference must not be paired with an older device observation.
        let mut reference = lock_recover(&self.presentation);
        let reference = reference.as_mut()?;
        let (clock, paused) = self.clock_with_pause();
        reference.observe(clock, paused)
    }

    fn is_buffering(&self) -> bool {
        let state = self.shared.lock();
        state.is_buffering(self.stream_instant())
    }
    fn is_paused(&self) -> bool {
        let state = self.shared.lock();
        state.prefill_at.is_some() || state.paused_at.is_some()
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
    fn delayed_audio_eof_reclassifies_only_the_final_empty_interval() {
        let mut state = CallbackState::new(1, 100, 200);
        state.enqueue(packet(1, 0, 2, &[0; 8])).unwrap();
        let mut output = [0_i16; 8];
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        assert_eq!(state.diagnostics.silence_frames, 6);
        assert_eq!(state.diagnostics.stalls, 1);
        state.finish_at(2);
        assert_eq!(state.diagnostics.media_frames, 2);
        assert_eq!(state.diagnostics.silence_frames, 0);
        assert_eq!(state.diagnostics.stalls, 0);
        assert_eq!(state.underruns, 0);
        assert!(state.stalled_since.is_none());

        // New PCM makes an earlier empty interval a real underrun.
        let mut state = CallbackState::new(1, 100, 200);
        state.enqueue(packet(1, 0, 2, &[0; 8])).unwrap();
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        state.enqueue(packet(1, 2, 4, &[0; 16])).unwrap();
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        state.finish_at(6);
        assert_eq!(state.diagnostics.silence_frames, 6);
        assert_eq!(state.diagnostics.stalls, 1);
        assert_eq!(state.underruns, 2);
    }

    fn queued_i16(state: &CallbackState) -> Vec<i16> {
        state
            .samples
            .iter()
            .map(|&sample| (sample >> 16) as i16)
            .collect()
    }

    #[test]
    fn active_device_callbacks_preserve_pcm_until_prefill_starts() {
        let mut state = CallbackState::new(1, 2, 4);
        state
            .enqueue(packet(1, 0, 2, &[1, 0, 2, 0, 3, 0, 4, 0]))
            .unwrap();
        let mut output = [99_i16; 4];
        write_callback_buffer(&mut state, &mut output, StreamInstant::ZERO, 0, false);
        assert_eq!(output, [0; 4]);
        assert_eq!(state.samples.len(), 4);
        assert_eq!(state.released_frames, 0);
        write_callback_buffer(&mut state, &mut output, StreamInstant::ZERO, 0, true);
        assert_eq!(output, [1, 2, 3, 4]);
        assert!(state.samples.is_empty());
        assert_eq!(state.released_frames, 2);
    }

    #[test]
    fn renderer_start_hold_preserves_pcm_and_prefill_until_release() {
        let mut state = CallbackState::new(1, 2, 4);
        state.prefill_at = Some(StreamInstant::ZERO);
        state.start_held = true;
        state
            .enqueue(packet(1, 0, 2, &[1, 0, 2, 0, 3, 0, 4, 0]))
            .unwrap();
        assert!(state.ready_to_start());
        let mut output = [99_i16; 4];
        let playback = StreamInstant::ZERO + Duration::from_secs(1);
        write_callback_buffer(&mut state, &mut output, playback, 0, true);
        assert_eq!(output, [0; 4]);
        assert_eq!(state.released_frames, 0);
        assert_eq!(state.samples.len(), 4);
        assert_eq!(state.prefill_at, Some(StreamInstant::ZERO));
        state.start_held = false;
        write_callback_buffer(&mut state, &mut output, playback, 0, true);
        assert_eq!(output, [1, 2, 3, 4]);
        assert_eq!(state.released_frames, 2);
        assert_eq!(state.paused_total_ns, 1_000_000_000);
        assert_eq!(state.diagnostics.silence_frames, 0);
    }

    #[test]
    fn video_lead_preserves_opening_pictures_and_pcm_until_the_authored_time() {
        // Same 1.001-second separation as the opening of the 4:3 Blade Runner disc.
        let mut state = CallbackState::new(1, 8, 16);
        let mut pcm = packet(1, 0, 2, &[1, 0, 2, 0, 3, 0, 4, 0]);
        pcm.pts_90khz = 94_185;
        state.enqueue(pcm).unwrap();
        state.lead.video_pts = Some(4_095); // Also works when PCM is queued first.
        state.finish_at(2);
        let start = StreamInstant::ZERO + Duration::from_millis(100);
        let mut block = [99_i16; 960]; // 10 ms at 48 kHz, stereo.
        for n in 0..100 {
            let at = start + Duration::from_millis(n * 10);
            state.write_output(&mut block, at, 0);
            assert_eq!(state.lead.position(at), Some(4_095 + n * 900));
            assert!(block.iter().all(|&x| x == 0));
            assert_eq!(state.released_frames, 0);
            assert_eq!(state.clock(at, 0, 0).rendered_frames, 0);
        }
        assert!(state.lead.before_device_start(StreamInstant::ZERO));
        // The last millisecond and the first PCM share a single device buffer.
        let at = start + Duration::from_secs(1);
        state.write_output(&mut block, at, 0);
        assert_eq!(&block[96..100], &[1, 2, 3, 4]);
        assert!(block[..96].iter().all(|&x| x == 0));
        assert_eq!(state.lead.position(at), Some(94_095));
        let first_pcm = at + Duration::from_millis(1);
        assert_eq!(state.lead.position(first_pcm), None);
        assert_eq!(state.segments.front().unwrap().starts_at, first_pcm);
        assert_eq!(state.clock(first_pcm, 0, 0).rendered_frames, 0);
        assert_eq!(state.diagnostics.media_frames, 2);
        assert_eq!(state.diagnostics.silence_frames, 0);
        assert_eq!(state.diagnostics.stalls, 0);
    }

    #[test]
    fn video_lead_pauses_and_is_discarded_on_epoch_change() {
        let mut state = CallbackState::new(1, 8, 16);
        let mut pcm = packet(1, 0, 2, &[1; 8]);
        pcm.pts_90khz = 90_000;
        state.lead.video_pts = Some(0);
        state.enqueue(pcm).unwrap();
        let t = StreamInstant::ZERO;
        state.write_output(&mut [0_i16; 4], t, 0);
        state.paused_at = Some(t + Duration::from_millis(250));
        state.resume_clock(t + Duration::from_millis(1250));
        assert_eq!(
            state.lead.position(t + Duration::from_millis(1250)),
            Some(22_500)
        );
        state.start_epoch(2);
        assert_eq!(state.lead.position(t + Duration::from_millis(1250)), None);
        state.lead.video_pts = Some(90_000); // Audio now starts before video.
        state
            .enqueue(packet(2, 0, 2, &[1, 0, 2, 0, 3, 0, 4, 0]))
            .unwrap();
        let mut output = [0_i16; 4];
        state.write_output(&mut output, t, 0);
        assert_eq!(output, [1, 2, 3, 4]);
    }

    #[test]
    fn prefill_shifts_video_deadlines_until_first_pcm_playback() {
        let time = |seconds| StreamInstant::ZERO + Duration::from_secs(seconds);
        let mut state = CallbackState::new(1, 2, 4);
        state.prefill_at = Some(time(1));
        state
            .enqueue(packet(1, 0, 2, &[1, 0, 2, 0, 3, 0, 4, 0]))
            .unwrap();
        let first_offset = state.pause_offset_ns(time(3));
        let later_offset = state.pause_offset_ns(time(5));
        let mut output = [0_i16; 4];
        write_callback_buffer(&mut state, &mut output, time(8), 0, false);
        assert!(state.prefill_at.is_some());
        assert_eq!(state.released_frames, 0);
        write_callback_buffer(&mut state, &mut output, time(11), 0, true);
        assert!(state.prefill_at.is_none());
        // The callback ran at 10 s but submitted PCM for playback at 11 s.
        // Sample zero is not yet playing, even though prefill has finished.
        assert!(state.is_buffering(time(10)));
        assert_eq!(state.clock(time(10), 0, 0).rendered_frames, 0);
        assert!(!state.is_buffering(time(11)));
        assert!(!state.is_buffering(time(12)));
        state.paused_at = Some(time(10));
        assert!(!state.is_buffering(time(10))); // allow the paused preview
        state.paused_at = None;
        let final_offset = state.pause_offset_ns(time(20));
        assert_eq!(final_offset, 10_000_000_000);
        // Pictures scheduled at different prefill times retain their media
        // spacing and use the first PCM playback instant as their origin.
        assert_eq!(3_000_000_000 + final_offset - first_offset, 11_000_000_000);
        assert_eq!(
            5_000_000_000 + 1_000_000_000 + final_offset - later_offset,
            12_000_000_000
        );
        assert_eq!(output, [1, 2, 3, 4]);
        assert_eq!(state.diagnostics.stalls, 0);
        // Silent startup can release prefill without a device segment.
        state.start_epoch(2);
        state.prefill_at = Some(time(20));
        state.finish_prefill(time(21));
        assert!(!state.is_buffering(time(21)));
    }

    #[test]
    fn user_pause_during_prefill_is_counted_once() {
        let time = |seconds| StreamInstant::ZERO + Duration::from_secs(seconds);
        let mut state = CallbackState::new(1, 2, 4);
        state.prefill_at = Some(time(1));
        state.paused_at = Some(time(2));
        state.resume_clock(time(4));
        assert_eq!(state.pause_offset_ns(time(4)), 3_000_000_000);
        state.enqueue(packet(1, 0, 2, &[0; 8])).unwrap();
        state.write_output(&mut [0_i16; 4], time(5), 0);
        assert_eq!(state.pause_offset_ns(time(6)), 4_000_000_000);
        state.start_epoch(2);
        state.prefill_at = Some(time(8));
        assert_eq!(state.pause_offset_ns(time(9)), 1_000_000_000);
    }

    #[test]
    fn callback_latency_survives_a_device_timestamp_reset() {
        let device = StreamInstant::ZERO + Duration::from_secs(100);
        let latency = Duration::from_millis(10);
        assert_eq!(
            callback_playback_instant(Duration::from_secs(1), device, device + latency),
            StreamInstant::ZERO + Duration::from_millis(1010)
        );
        assert_eq!(
            callback_playback_instant(
                Duration::from_secs(3),
                StreamInstant::ZERO,
                StreamInstant::ZERO + latency
            ),
            StreamInstant::ZERO + Duration::from_millis(3010)
        );
        assert_eq!(
            callback_playback_instant(Duration::from_secs(3), device + latency, device),
            StreamInstant::ZERO + Duration::from_millis(2990)
        );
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
            queued_i16(&state),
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
        let stereo = AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: WireSampleFormat::Signed16LittleEndian,
        };
        assert!(
            choose_config(
                configs,
                AudioConfig {
                    channels: 6,
                    ..stereo
                }
            )
            .is_none()
        );
        assert_eq!(choose_config(configs, stereo).unwrap().channels(), 2);
        assert_eq!(
            choose_config(
                [range(6, 48_000, SampleFormat::F32)],
                AudioConfig {
                    channels: 6,
                    ..stereo
                }
            )
            .unwrap()
            .channels(),
            6
        );
        let cd = AudioConfig {
            sample_rate: 44_100,
            ..stereo
        };
        assert!(choose_config(configs, cd).is_none());
        assert_eq!(
            choose_config([range(2, 44_100, SampleFormat::I16)], cd)
                .unwrap()
                .sample_rate(),
            44_100
        );
        let high_resolution = AudioConfig {
            sample_rate: 96_000,
            format: WireSampleFormat::Signed24LittleEndian,
            ..stereo
        };
        assert!(choose_config([range(2, 96_000, SampleFormat::I16)], high_resolution).is_none());
        assert_eq!(
            choose_config([range(2, 96_000, SampleFormat::I32)], high_resolution)
                .unwrap()
                .sample_format(),
            SampleFormat::I32
        );
    }

    #[test]
    fn cd_rate_drives_prefill_and_rendered_clock() {
        let config = AudioConfig {
            epoch: 1,
            sample_rate: 44_100,
            channels: 2,
            format: WireSampleFormat::Signed16LittleEndian,
        };
        let mut state = CallbackState::with_config(config, 48_000, 96_000, None);
        state
            .enqueue(packet(1, 0, 44_099, &vec![0; 44_099 * 4]))
            .unwrap();
        assert!(!state.ready_to_start());
        state.enqueue(packet(1, 44_099, 1, &[0; 4])).unwrap();
        assert!(state.ready_to_start());
        let mut output = [0_i32; 882];
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        let clock = state.clock(StreamInstant::ZERO + Duration::from_millis(10), 0, 0);
        assert_eq!(clock.sample_rate, 44_100);
        assert_eq!(clock.rendered_frames, 441);
    }

    #[test]
    fn six_channel_24_bit_pcm_preserves_precision_and_map() {
        let config = AudioConfig {
            epoch: 3,
            sample_rate: 48_000,
            channels: 6,
            format: WireSampleFormat::Signed24LittleEndian,
        };
        let map = "FL,FC,FR,SL,SR,LFE".parse().unwrap();
        let mut state = CallbackState::with_config(config, 2, 12, Some(map));
        let samples = [
            1, 0, 0, 2, 0, 0, 3, 0, 0, 4, 0, 0, 5, 0, 0, 0xff, 0xff, 0xff,
        ];
        state.enqueue(packet(3, 0, 1, &samples)).unwrap();
        let mut output = [0_i32; 6];
        state.write_output(&mut output, StreamInstant::ZERO, 0);
        assert_eq!(output, [256, 768, 512, 1280, -256, 1024]);
    }

    #[test]
    fn callback_state_accepts_exact_bounded_contiguous_pcm() {
        let mut state = CallbackState::new(4, 3, 6);
        let two_frames = [1, 0, 2, 0, 3, 0, 4, 0];
        assert!(!state.ready_to_start());
        assert_eq!(state.enqueue(packet(4, 10, 2, &two_frames)), Ok(()));
        assert!(!state.ready_to_start());
        assert_eq!(queued_i16(&state), [1, 2, 3, 4]);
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
    fn proxy_prefill_respects_rate_capacity_and_epoch_reset() {
        for (rate, capacity, expected) in [
            (48_000, 72_000, 24_000),
            (96_000, 72_000, 48_000),
            (44_100, 72_000, 22_050),
            (48_000, 3_000, 3_000),
        ] {
            let config = AudioConfig {
                epoch: 1,
                sample_rate: rate,
                channels: 2,
                format: WireSampleFormat::Signed16LittleEndian,
            };
            let mut state =
                CallbackState::with_config(config, capacity, capacity as usize * 2, None);
            state.use_proxy_prefill();
            for epoch in [1, 2] {
                state.start_epoch(epoch);
                let frames = expected - 1;
                state
                    .enqueue(packet(epoch, 0, frames, &vec![0; frames as usize * 4]))
                    .unwrap();
                assert!(!state.ready_to_start());
                state
                    .enqueue(packet(epoch, u64::from(frames), 1, &[0; 4]))
                    .unwrap();
                assert!(state.ready_to_start());
            }
        }
    }

    #[test]
    fn high_rate_pcm_starts_after_bounded_frame_prefill() {
        let config = AudioConfig {
            epoch: 1,
            sample_rate: 96_000,
            channels: 2,
            format: WireSampleFormat::Signed24LittleEndian,
        };
        let mut state = CallbackState::with_config(config, 96_000, 192_000, None);
        state
            .enqueue(packet(1, 0, 47_999, &vec![0; 47_999 * 6]))
            .unwrap();
        assert!(!state.ready_to_start());
        state.enqueue(packet(1, 47_999, 1, &[0; 6])).unwrap();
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
        assert_eq!(queued_i16(&state), [1, 2, 0, 0, 3, 4]);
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
