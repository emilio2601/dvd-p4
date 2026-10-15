//! Bounded UART logging for playback. Producers never wait for UART output.
#![allow(unsafe_code)]

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::{
    fmt::{self, Write as _},
    io::{self, Write as _},
    sync::{
        OnceLock,
        atomic::{AtomicU32, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

const QUEUE_DEPTH: usize = 4;
const LINE_BYTES: usize = 512;
#[cfg(target_os = "espidf")]
const WORKER_STACK: usize = 4 * 1024;
#[cfg(not(target_os = "espidf"))]
const WORKER_STACK: usize = 64 * 1024;

static LOGGER: AsyncLogger = AsyncLogger {
    sender: OnceLock::new(),
    dropped: AtomicU32::new(0),
    pending: AtomicUsize::new(0),
    peak_pending: AtomicUsize::new(0),
};

struct AsyncLogger {
    sender: OnceLock<SyncSender<LogLine>>,
    dropped: AtomicU32,
    pending: AtomicUsize,
    peak_pending: AtomicUsize,
}

/// A complete, fixed-size log record. A caller can keep this after a full queue
/// and retry it at a later safe point.
pub(crate) struct LogLine {
    bytes: [u8; LINE_BYTES],
    len: usize,
}

impl LogLine {
    pub(crate) fn new(level: Level, target: &str, args: fmt::Arguments<'_>) -> Self {
        let mut line = Self {
            bytes: [0; LINE_BYTES],
            len: 0,
        };
        #[cfg(target_os = "espidf")]
        let timestamp = unsafe { esp_idf_svc::sys::esp_log_timestamp() };
        #[cfg(not(target_os = "espidf"))]
        let timestamp = 0;
        let marker = match level {
            Level::Error => 'E',
            Level::Warn => 'W',
            Level::Info => 'I',
            Level::Debug => 'D',
            Level::Trace => 'V',
        };
        let _ = write!(line, "{marker} ({timestamp}) {target}: {args}");
        line.push(b'\n');
        line
    }

    fn push(&mut self, byte: u8) {
        if self.len < self.bytes.len() {
            self.bytes[self.len] = byte;
            self.len += 1;
        } else if byte == b'\n' {
            self.bytes[self.bytes.len() - 1] = b'\n';
        }
    }
}

impl fmt::Write for LogLine {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let room = self.bytes.len().saturating_sub(self.len + 1);
        let mut count = room.min(value.len());
        while !value.is_char_boundary(count) {
            count -= 1;
        }
        self.bytes[self.len..self.len + count].copy_from_slice(&value.as_bytes()[..count]);
        self.len += count;
        Ok(())
    }
}

impl Log for AsyncLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= Level::Info
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            let line = LogLine::new(record.level(), record.target(), *record.args());
            if self.try_enqueue(line).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn flush(&self) {}
}

impl AsyncLogger {
    // Return the fixed record without allocating on the logging path.
    #[allow(clippy::result_large_err)]
    fn try_enqueue(&self, line: LogLine) -> Result<(), LogLine> {
        let Some(sender) = self.sender.get() else {
            return Err(line);
        };
        let pending = self.pending.fetch_add(1, Ordering::Relaxed) + 1;
        match sender.try_send(line) {
            Ok(()) => {
                self.peak_pending.fetch_max(pending, Ordering::Relaxed);
                Ok(())
            }
            Err(TrySendError::Full(line) | TrySendError::Disconnected(line)) => {
                self.pending.fetch_sub(1, Ordering::Relaxed);
                Err(line)
            }
        }
    }
}

/// A full queue returns the owned record. The caller decides when to retry.
#[allow(clippy::result_large_err)]
pub(crate) fn try_enqueue(line: LogLine) -> Result<(), LogLine> {
    LOGGER.try_enqueue(line)
}

pub(crate) fn dropped() -> u32 {
    LOGGER.dropped.load(Ordering::Relaxed)
}

pub(crate) fn peak_pending() -> usize {
    LOGGER.peak_pending.load(Ordering::Relaxed)
}

pub(crate) fn initialize() {
    let (sender, receiver) = mpsc::sync_channel(QUEUE_DEPTH);
    if spawn_worker(receiver).is_err() {
        esp_idf_svc::log::EspLogger::initialize_default();
        log::warn!("async UART worker unavailable; using direct logging");
        return;
    }
    assert!(
        LOGGER.sender.set(sender).is_ok(),
        "initialize UART logger once"
    );
    log::set_logger(&LOGGER).expect("install UART logger once");
    log::set_max_level(LevelFilter::Info);
}

#[cfg(target_os = "espidf")]
fn spawn_worker(receiver: Receiver<LogLine>) -> io::Result<thread::JoinHandle<()>> {
    let mut config = unsafe { esp_idf_svc::sys::esp_pthread_get_default_config() };
    let original_caps = config.stack_alloc_caps;
    config.stack_alloc_caps =
        esp_idf_svc::sys::MALLOC_CAP_SPIRAM | esp_idf_svc::sys::MALLOC_CAP_8BIT;
    // SAFETY: Only this main task's next pthread creation uses the temporary
    // stack capability. ESP-IDF is configured to allow external task stacks.
    if unsafe { esp_idf_svc::sys::esp_pthread_set_cfg(&config) } != 0 {
        return Err(io::Error::other("configure UART worker PSRAM stack"));
    }
    let worker = thread::Builder::new()
        .name("uart-log".into())
        .stack_size(WORKER_STACK)
        .spawn(move || run_worker(receiver));
    config.stack_alloc_caps = original_caps;
    // SAFETY: Restore the main task's default stack capability before it
    // creates any playback threads.
    assert_eq!(unsafe { esp_idf_svc::sys::esp_pthread_set_cfg(&config) }, 0);
    worker
}

#[cfg(not(target_os = "espidf"))]
fn spawn_worker(receiver: Receiver<LogLine>) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("uart-log".into())
        .stack_size(WORKER_STACK)
        .spawn(move || run_worker(receiver))
}

fn run_worker(receiver: Receiver<LogLine>) {
    #[cfg(target_os = "espidf")]
    crate::playback_engine::set_task_priority(0);
    let stdout = io::stdout();
    let mut last_drop_report = Instant::now();
    let mut reported_drops = 0;
    while let Ok(line) = receiver.recv() {
        let mut out = stdout.lock();
        let _ = out.write_all(&line.bytes[..line.len]);
        LOGGER.pending.fetch_sub(1, Ordering::Relaxed);
        let drops = LOGGER.dropped.load(Ordering::Relaxed);
        if drops != reported_drops && last_drop_report.elapsed() >= Duration::from_secs(5) {
            let _ = writeln!(out, "W uart_log dropped_total={drops}");
            reported_drops = drops;
            last_drop_report = Instant::now();
        }
    }
}
