//! Cross-platform canonical PCM sink built on CPAL.

use std::{
    collections::VecDeque,
    error::Error,
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use cpal::{
    BufferSize, FromSample, OutputCallbackInfo, Sample, SampleFormat, SizedSample, Stream,
    StreamConfig, StreamInstant,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use dvd_p4_companion_protocol::{AudioConfig, AudioData, Clock, SampleFormat as WireSampleFormat};

const CHANNELS: usize = 2;
const SAMPLE_RATE: u32 = 48_000;
const MAX_CLOCK_SEGMENTS: usize = 64;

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
    /// PCM bytes did not contain exactly two little-endian samples per frame.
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

/// Project-owned host audio boundary used by the companion session.
pub trait AudioSink {
    /// Sink-specific failure.
    type Error: Error + Send + Sync + 'static;

    /// Adds a complete, already validated canonical PCM packet to the bounded
    /// callback queue.
    ///
    /// # Errors
    ///
    /// Returns an error if the packet cannot be accepted atomically.
    fn enqueue(&self, packet: AudioData<'_>) -> Result<(), Self::Error>;

    /// Returns the audio-master rendered-sample observation.
    fn clock(&self) -> Clock;

    /// Takes sample-frame capacity released by the audio callback since the
    /// prior call.
    fn take_released_frames(&self) -> u32;

    /// Discards queued and pending clock state for a disconnected session.
    fn reset(&self);
}

/// CPAL-backed 48 kHz stereo audio sink.
pub struct CpalAudioSink {
    stream: Stream,
    shared: Arc<Mutex<CallbackState>>,
    underrun_events: Arc<AtomicU32>,
    monotonic_origin: Instant,
    device_description: String,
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
        if capacity_frames == 0 {
            return Err(AudioSinkError::InvalidConfiguration);
        }
        let sample_capacity = usize::try_from(capacity_frames)
            .ok()
            .and_then(|frames| frames.checked_mul(CHANNELS))
            .ok_or(AudioSinkError::InvalidConfiguration)?;

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or(AudioSinkError::NoOutputDevice)?;
        let device_description = device.description().map_or_else(
            |_| "unknown output device".to_owned(),
            |description| description.to_string(),
        );
        let supported = select_supported_config(&device)?;
        let sample_format = supported.sample_format();
        let mut stream_config = supported.config();
        stream_config.buffer_size = BufferSize::Default;

        let shared = Arc::new(Mutex::new(CallbackState::new(
            config.epoch,
            capacity_frames,
            sample_capacity,
        )));
        let underrun_events = Arc::new(AtomicU32::new(0));
        let stream = build_stream(
            &device,
            stream_config,
            sample_format,
            Arc::clone(&shared),
            Arc::clone(&underrun_events),
        )?;
        stream
            .play()
            .map_err(|error| AudioSinkError::Backend(error.to_string()))?;

        Ok(Self {
            stream,
            shared,
            underrun_events,
            monotonic_origin: Instant::now(),
            device_description,
        })
    }

    /// Human-readable selected output device.
    #[must_use]
    pub fn device_description(&self) -> &str {
        &self.device_description
    }

    /// Clears queued media and starts a later discontinuity epoch without
    /// reopening the platform device.
    ///
    /// # Errors
    ///
    /// Returns an error when `config` is not the canonical sink format.
    pub fn start_epoch(&self, config: AudioConfig) -> Result<(), AudioSinkError> {
        validate_config(config)?;
        self.underrun_events.store(0, Ordering::Relaxed);
        lock_recover(&self.shared).start_epoch(config.epoch);
        Ok(())
    }

    /// Converts a sink-clock deadline into a duration from the current host
    /// monotonic instant.
    #[must_use]
    pub fn remaining_until(&self, monotonic_ns: u64) -> Duration {
        let now = u64::try_from(self.monotonic_origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        Duration::from_nanos(monotonic_ns.saturating_sub(now))
    }
}

impl AudioSink for CpalAudioSink {
    type Error = AudioSinkError;

    fn enqueue(&self, packet: AudioData<'_>) -> Result<(), Self::Error> {
        lock_recover(&self.shared).enqueue(packet)
    }

    fn clock(&self) -> Clock {
        let stream_now = self.stream.now();
        let monotonic_ns =
            u64::try_from(self.monotonic_origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let underrun_events = self.underrun_events.load(Ordering::Relaxed);
        lock_recover(&self.shared).clock(stream_now, monotonic_ns, underrun_events)
    }

    fn take_released_frames(&self) -> u32 {
        let mut shared = lock_recover(&self.shared);
        let released = shared.released_frames;
        shared.released_frames = 0;
        released
    }

    fn reset(&self) {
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

fn select_supported_config(
    device: &cpal::Device,
) -> Result<cpal::SupportedStreamConfig, AudioSinkError> {
    let configs = device
        .supported_output_configs()
        .map_err(|error| AudioSinkError::Backend(error.to_string()))?;
    configs
        .filter(|config| {
            usize::from(config.channels()) == CHANNELS && config.contains_rate(SAMPLE_RATE)
        })
        .filter_map(|config| {
            format_priority(config.sample_format())
                .map(|priority| (priority, config.with_sample_rate(SAMPLE_RATE)))
        })
        .min_by_key(|(priority, _)| *priority)
        .map(|(_, config)| config)
        .ok_or(AudioSinkError::UnsupportedCanonicalFormat)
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
    let callback_underruns = Arc::clone(&underrun_events);
    device
        .build_output_stream(
            config,
            move |output: &mut [T], info| {
                write_callback(output, info, &shared, &callback_underruns);
            },
            move |_| {
                underrun_events.fetch_add(1, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|error| AudioSinkError::Backend(error.to_string()))
}

fn write_callback<T>(
    output: &mut [T],
    info: &OutputCallbackInfo,
    shared: &Arc<Mutex<CallbackState>>,
    underrun_events: &AtomicU32,
) where
    T: Sample + FromSample<i16>,
{
    let silence = T::from_sample(0_i16);
    let Ok(mut state) = shared.try_lock() else {
        output.fill(silence);
        underrun_events.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let output_frames = output.len() / CHANNELS;
    let queued_frames = state.samples.len() / CHANNELS;
    let media_frames = output_frames.min(queued_frames);
    let first_sample = state
        .next_enqueue_sample
        .unwrap_or(0)
        .saturating_sub(u64::try_from(queued_frames).unwrap_or(u64::MAX));

    for sample in &mut output[..media_frames * CHANNELS] {
        *sample = T::from_sample(state.samples.pop_front().unwrap_or(0));
    }
    output[media_frames * CHANNELS..].fill(silence);

    if media_frames != 0 {
        state.push_segment(PlaybackSegment {
            first_sample,
            frames: u32::try_from(media_frames).unwrap_or(u32::MAX),
            starts_at: info.timestamp().playback,
        });
        state.released_frames = state
            .released_frames
            .saturating_add(u32::try_from(media_frames).unwrap_or(u32::MAX));
    }
    if media_frames < output_frames {
        state.underruns = state.underruns.saturating_add(1);
    }
}

#[derive(Debug)]
struct CallbackState {
    epoch: u32,
    capacity_frames: u32,
    samples: VecDeque<i16>,
    next_enqueue_sample: Option<u64>,
    segments: VecDeque<PlaybackSegment>,
    released_frames: u32,
    underruns: u32,
}

impl CallbackState {
    fn new(epoch: u32, capacity_frames: u32, sample_capacity: usize) -> Self {
        Self {
            epoch,
            capacity_frames,
            samples: VecDeque::with_capacity(sample_capacity),
            next_enqueue_sample: None,
            segments: VecDeque::with_capacity(MAX_CLOCK_SEGMENTS),
            released_frames: 0,
            underruns: 0,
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
            .and_then(|frames| frames.checked_mul(CHANNELS * size_of::<i16>()))
            .ok_or(AudioSinkError::InvalidSamples)?;
        if packet.frames == 0 || packet.samples_le.len() != expected_bytes {
            return Err(AudioSinkError::InvalidSamples);
        }
        if let Some(expected) = self.next_enqueue_sample
            && packet.first_sample != expected
        {
            return Err(AudioSinkError::NonContiguous {
                expected,
                actual: packet.first_sample,
            });
        }
        let queued_frames = u32::try_from(self.samples.len() / CHANNELS).unwrap_or(u32::MAX);
        let available = self.capacity_frames.saturating_sub(queued_frames);
        if packet.frames > available {
            return Err(AudioSinkError::QueueFull {
                available,
                requested: packet.frames,
            });
        }
        let next_enqueue_sample = packet
            .first_sample
            .checked_add(u64::from(packet.frames))
            .ok_or(AudioSinkError::InvalidSamples)?;
        let (samples, remainder) = packet.samples_le.as_chunks::<{ size_of::<i16>() }>();
        if !remainder.is_empty() {
            return Err(AudioSinkError::InvalidSamples);
        }
        self.samples
            .extend(samples.iter().copied().map(i16::from_le_bytes));
        self.next_enqueue_sample = Some(next_enqueue_sample);
        Ok(())
    }

    fn push_segment(&mut self, segment: PlaybackSegment) {
        if self.segments.len() == MAX_CLOCK_SEGMENTS {
            self.segments.pop_front();
        }
        self.segments.push_back(segment);
    }

    fn clock(&mut self, now: StreamInstant, monotonic_ns: u64, underrun_events: u32) -> Clock {
        while self.segments.len() > 1 && self.segments[1].starts_at <= now {
            self.segments.pop_front();
        }
        let rendered_frames = self.segments.front().map_or(0, |segment| {
            let elapsed = now.duration_since(segment.starts_at).as_nanos();
            let elapsed_frames = elapsed
                .saturating_mul(u128::from(SAMPLE_RATE))
                .checked_div(1_000_000_000)
                .unwrap_or(0)
                .min(u128::from(segment.frames));
            segment
                .first_sample
                .saturating_add(u64::try_from(elapsed_frames).unwrap_or(u64::MAX))
        });
        Clock {
            epoch: self.epoch,
            sample_rate: SAMPLE_RATE,
            rendered_frames,
            monotonic_ns,
            queued_frames: u32::try_from(self.samples.len() / CHANNELS).unwrap_or(u32::MAX),
            underruns: self.underruns.saturating_add(underrun_events),
        }
    }

    fn reset(&mut self) {
        self.samples.clear();
        self.next_enqueue_sample = None;
        self.segments.clear();
        self.released_frames = 0;
        self.underruns = 0;
    }

    fn start_epoch(&mut self, epoch: u32) {
        self.epoch = epoch;
        self.reset();
    }
}

#[derive(Clone, Copy, Debug)]
struct PlaybackSegment {
    first_sample: u64,
    frames: u32,
    starts_at: StreamInstant,
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
    fn callback_state_accepts_exact_bounded_contiguous_pcm() {
        let mut state = CallbackState::new(4, 3, 6);
        let two_frames = [1, 0, 2, 0, 3, 0, 4, 0];
        assert_eq!(state.enqueue(packet(4, 10, 2, &two_frames)), Ok(()));
        assert_eq!(
            state.samples.iter().copied().collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(
            state.enqueue(packet(4, 13, 1, &[0; 4])),
            Err(AudioSinkError::NonContiguous {
                expected: 12,
                actual: 13
            })
        );
        assert_eq!(
            state.enqueue(packet(4, 12, 2, &[0; 8])),
            Err(AudioSinkError::QueueFull {
                available: 1,
                requested: 2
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
        assert!(state.segments.is_empty());
        assert_eq!(state.released_frames, 0);
        assert_eq!(state.underruns, 0);
        assert_eq!(state.enqueue(packet(5, 0, 1, &[0; 4])), Ok(()));
    }
}
